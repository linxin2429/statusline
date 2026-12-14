// 单一可执行文件 statusline：默认是 Claude Code 状态栏（读取 ccstatusline 配置），`codex` 子命令是 Codex 状态栏。

// 公共工具（数字格式、缓存、时间、超链接等）供 widget 组使用，组实现合入前部分函数尚无调用者
#[allow(dead_code)]
mod claude;
mod codex;
#[allow(dead_code)]
mod sys;
#[allow(dead_code)]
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
