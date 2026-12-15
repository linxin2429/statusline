// 单一可执行文件 statusline：默认是 Claude Code 状态栏（读取 ccstatusline 配置），`codex` 子命令是 Codex 状态栏。

mod claude;
mod codex;
mod progress;
mod sys;
#[cfg(test)]
mod testing;
mod tokenizer;

use std::process::ExitCode;

fn main() -> ExitCode {
    sys::tune_malloc();
    match std::env::args_os().nth(1) {
        Some(arg) if arg == "codex" => codex::run(),
        _ => claude::main(),
    }
}
