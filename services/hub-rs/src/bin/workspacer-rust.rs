fn main() -> std::process::ExitCode {
    let args = workspacer_hub::cli::CommandLine::parse_compatible();
    workspacer_hub::cli::before_start(&args);
    // Windows gives the main thread 1 MB, less than a debug build needs.
    let program = std::thread::Builder::new()
        .name("workspacer".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| run(args));
    match program.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(error) => {
            eprintln!("workspacer: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run(args: workspacer_hub::cli::CommandLine) -> std::process::ExitCode {
    claudemon::memory::keep_trimmed();
    match workspacer_hub::cli::run(args).await {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("workspacer: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
