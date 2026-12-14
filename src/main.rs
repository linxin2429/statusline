// 单一可执行文件 statusline：默认是 Claude Code 状态栏（读取 ccstatusline 配置），`codex` 子命令是 Codex 状态栏。

mod claude;
mod codex;
mod sys;
mod tokenizer;

fn main() -> std::process::ExitCode {
    sys::tune_malloc();
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "codex") {
        return codex::run();
    }
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if args.iter().any(|a| a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    // 渲染、--hook 与 --config 解析
    let code = claude::run(args);
    std::process::exit(code);
}
