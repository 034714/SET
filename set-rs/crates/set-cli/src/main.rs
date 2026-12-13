//! SET 命令行入口。
//!
//! 当前仅提供版本/帮助与环境自检；后续将承载：
//! - `set-cli backtest`：回测（迁移 sim.runner）
//! - `set-cli paper`：模拟盘/行情服务
//! - `set-cli live`：实盘（需显式开启与二次确认）
//! - `set-cli gui`：启动原生界面（GUI 接入后）

use set_broker::{RiskLimits, RiskManager};
use set_core::config::StrategyConfig;

fn print_help() {
    println!(
        "Self-Evolving Trader (Rust) v{ver}\n\
         \n\
         用法:\n\
         \x20 set-cli                运行自检\n\
         \x20 set-cli --version       显示版本\n\
         \x20 set-cli --help          显示帮助\n\
         \n\
         说明: 回测/模拟盘/实盘/GUI 子命令将在后续版本提供。",
        ver = set_core::version()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("set-cli {}", set_core::version());
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return;
    }

    println!("Self-Evolving Trader (Rust) v{}", set_core::version());

    let cfg = StrategyConfig::default();
    println!(
        "config: warmup_bars={} max_bars={} atr_period={} min_tp1_atr={}",
        cfg.warmup_bars, cfg.max_bars, cfg.atr_period, cfg.min_tp1_atr
    );

    let rm = RiskManager::new(RiskLimits::default());
    println!("risk: kill_switch={}", rm.is_killed());

    println!("OK: core/broker loaded (headless; data/exchange/decision/GUI in progress)");
}
