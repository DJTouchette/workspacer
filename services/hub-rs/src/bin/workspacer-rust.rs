fn main() -> std::process::ExitCode {
    let args = workspacer_hub::cli::CommandLine::parse_compatible();
    workspacer_hub::cli::before_start(&args);
    run(args)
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
