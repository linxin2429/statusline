mod codex;
mod sys;
#[allow(dead_code)]
mod tokenizer;

fn main() -> std::process::ExitCode {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "codex") {
        return codex::run();
    }
    println!("Hello, world!");
    std::process::ExitCode::SUCCESS
}
