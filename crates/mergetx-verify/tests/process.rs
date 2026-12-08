use mergetx_verify::process::{Limits, run};
use std::{process::Command, thread, time::Duration};

#[test]
fn helper() {
    match std::env::var("MERGETX_PROCESS_TEST").as_deref() {
        Ok("sleep") => {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "helper", "--nocapture"])
                .env("MERGETX_PROCESS_TEST", "grandchild")
                .spawn()
                .unwrap();
            thread::sleep(Duration::from_secs(20));
            child.wait().unwrap();
        }
        Ok("grandchild") => thread::sleep(Duration::from_secs(20)),
        Ok("overflow") => {
            for _ in 0..10000 {
                println!("{}", "x".repeat(1024));
            }
        }
        _ => {}
    }
}
#[test]
fn timeout_reaps_group_and_output_overflow_fails_closed() {
    let exe = std::env::current_exe().unwrap();
    for (mode, expected) in [
        ("sleep", "process_timeout"),
        ("overflow", "output_limit_exceeded"),
    ] {
        let started = std::time::Instant::now();
        let result = run(
            exe.to_str().unwrap(),
            &["--exact", "helper", "--nocapture"],
            &std::env::temp_dir(),
            &[("MERGETX_PROCESS_TEST", mode)],
            None,
            &Limits {
                timeout_secs: 1,
                max_output_bytes: 4096,
            },
        );
        assert!(result.unwrap_err().contains(expected));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "descendants retained pipe handles"
        );
    }
}
