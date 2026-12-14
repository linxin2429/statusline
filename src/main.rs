// 单一可执行文件 statusline：默认是 Claude Code 状态栏（读取 ccstatusline 配置），`codex` 子命令是 Codex 状态栏。

mod claude;
mod codex;
mod progress;
mod sys;
#[cfg(test)]
mod testing;
mod tokenizer;

fn main() -> std::process::ExitCode {
    sys::tune_malloc();
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "codex") {
        return codex::run();
    }
    // 参数含路径（--config），替换无效字节会读错文件，所以非 UTF-8 参数直接报错。
    let args: Vec<String> = match std::env::args_os().skip(1).map(|arg| arg.into_string()).collect() {
        Ok(args) => args,
        Err(arg) => {
            eprintln!("statusline: 参数不是有效的 UTF-8: {}", arg.to_string_lossy());
            return std::process::ExitCode::FAILURE;
        }
    };
    if args.iter().any(|a| a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    // 渲染、--hook 与 --config 解析
    let code = claude::run(args);
    std::process::exit(code);
}
