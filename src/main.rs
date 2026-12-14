// 单一可执行文件 statusline：默认是 Claude Code 状态栏（读取 ccstatusline 配置），`codex` 子命令是 Codex 状态栏。

// 公共工具（数字格式、缓存、时间、超链接等）供 widget 组使用，组实现合入前部分函数尚无调用者
#[allow(dead_code)]
mod claude;
#[allow(dead_code)]
mod sys;

fn main() {
    sys::tune_malloc();
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let code = if args.first().map(String::as_str) == Some("codex") {
        // Codex 模式在 src/codex 合并后接入
        eprintln!("statusline: codex 模式尚未接入");
        2
    } else if args.iter().any(|a| a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        0
    } else {
        // 渲染、--hook 与 --config 解析
        claude::run(args)
    };
    std::process::exit(code);
}
