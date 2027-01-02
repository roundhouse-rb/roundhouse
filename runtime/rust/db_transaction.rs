// Support for generated synchronous write transactions only.
thread_local! {
    // A block transaction can issue many statements. Hold one production
    // pool slot across them, including reads on the same thread.
    static LEASE: RefCell<Option<std::sync::MutexGuard<'static, Connection>>> =
        const { RefCell::new(None) };
}

impl Db {
    /// Keep a single connection for the complete synchronous write block.
    /// rusqlite rolls back an unfinished transaction during unwinding.
    pub(crate) fn write_transaction(body: impl FnOnce() -> bool) -> rusqlite::Result<()> {
        struct Lease;
        impl Drop for Lease {
            fn drop(&mut self) {
                LEASE.with(|slot| slot.borrow_mut().take());
            }
        }
        let _lease = if CONN.with(|c| c.borrow().is_none()) && LEASE.with(|c| c.borrow().is_none())
        {
            let pool = PROD_POOL.get().expect("db not initialized");
            let guard = pool
                .iter()
                .find_map(|s| s.try_lock().ok())
                .unwrap_or_else(|| pool[0].lock().expect("prod DB mutex poisoned"));
            LEASE.with(|slot| *slot.borrow_mut() = Some(guard));
            Some(Lease)
        } else {
            None
        };
        // The transaction's Drop rolls back during unwinding. Release the
        // pool guard outside the unwind, then propagate the original panic.
        // Otherwise one failed query poisons the only slot in a small pool.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_conn(|conn| {
                let tx = conn.unchecked_transaction()?;
                if body() { tx.commit() } else { tx.rollback() }
            })
        }));
        drop(_lease);
        match result {
            Ok(outcome) => outcome,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}
