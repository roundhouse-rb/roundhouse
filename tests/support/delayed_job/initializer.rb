Delayed::Worker.max_attempts = 0
Delayed::Worker.max_run_time = 7200
Delayed::Worker.default_queue_name = "default"
Delayed::Worker.delay_jobs = !Rails.env.production?
Delayed::Worker.destroy_failed_jobs = false
Delayed::Worker.default_priority = 10
Delayed::Worker.queue_attributes = { own: { priority: -3 }, "low" => { priority: 4 } }
