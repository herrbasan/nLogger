use nlogger::{Config, Level, Logger, Meta};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: emit_parity <logs_dir> [roll_dir]");
        std::process::exit(2);
    }

    let dir = PathBuf::from(&args[1]);
    let logger = Logger::new(
        Config::new("parity", &dir)
            .with_level(Level::Debug)
            .with_stdout_echo(false),
    )
    .expect("init parity logger");

    logger.debug("System", "boot sequence");
    logger.info("System", "server ready");
    logger.info_meta(
        "Http",
        "request complete",
        Meta::new()
            .field("status", 200u16)
            .field("ok", true)
            .field("path", "/health"),
    );
    logger.warn("Parser", "line one\nline two\twith   spaces");
    logger.error_meta(
        "Database",
        "write failed",
        Meta::new().field("code", "E_IO").field("retry", false),
    );

    if let Some(roll_arg) = args.get(2) {
        let roll_dir = PathBuf::from(roll_arg);
        let roller = Logger::new(
            Config::new("roll", &roll_dir)
                .with_max_file_size_bytes(220)
                .with_max_main_log_files(3)
                .with_stdout_echo(false),
        )
        .expect("init roll logger");

        for i in 0..8 {
            roller.info("Roll", &format!("seq-{i:02}-{}", "a".repeat(80)));
        }
        roller.warn("Oversize", &"ü".repeat(400));
    }
}
