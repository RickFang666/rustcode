//! RustCode 命令行入口。
//!
//! M0 阶段提供四个命令，用于验证核心链路（也是后续 GUI 的调试工具）：
//! `cat` 高亮预览、`search` 全局搜索、`check` 语法检查、`bench` 微基准。

mod cli;

fn main() {
    std::process::exit(cli::run(std::env::args().skip(1)));
}

/// 供集成测试调用的内部入口。
pub fn run_with_args(args: &[String]) -> i32 {
    cli::run(args.iter().cloned())
}
