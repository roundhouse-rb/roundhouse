//! Query specialization is a policy of one compilation. Keep it separate
//! from schema checking and from the target's ability to execute a relation.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueryOptimization {
    #[default]
    On,
    Off,
}

thread_local! {
    static CURRENT: Cell<QueryOptimization> = const { Cell::new(QueryOptimization::On) };
}

impl std::str::FromStr for QueryOptimization {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            _ => Err("--query-optimization expects on or off"),
        }
    }
}

impl QueryOptimization {
    pub fn current() -> Self {
        CURRENT.get()
    }

    /// Scope the policy to one compiler invocation, including nested emits.
    pub fn with<T>(self, run: impl FnOnce() -> T) -> T {
        struct Restore(QueryOptimization);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.set(self.0);
            }
        }
        let _restore = Restore(CURRENT.replace(self));
        run()
    }
}

#[cfg(test)]
mod tests {
    use super::QueryOptimization::{self, Off, On};

    #[test]
    fn nested_and_interrupted_compilations_restore_the_query_policy() {
        assert_eq!(QueryOptimization::current(), On);
        Off.with(|| {
            On.with(|| assert_eq!(QueryOptimization::current(), On));
            assert_eq!(QueryOptimization::current(), Off);
            let result = std::panic::catch_unwind(|| On.with(|| panic!("aborted")));
            assert!(result.is_err());
            assert_eq!(QueryOptimization::current(), Off);
        });
        assert_eq!(QueryOptimization::current(), On);
    }
}
