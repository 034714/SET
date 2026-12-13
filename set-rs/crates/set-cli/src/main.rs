//! SET 命令行入口。
//!
//! 当前提供：
//! - 版本/帮助与环境自检；
//! - `data inspect <csv>`：读取并概览 CSV K 线（验证数据管线）。
//!
//! 后续将承载：
//! - `set-cli backtest`：回测（迁移 sim.runner）
//! - `set-cli paper`：模拟盘/行情服务
//! - `set-cli live`：实盘（需显式开启与二次确认）
//! - `set-cli gui`：启动原生界面（GUI 接入后）

use set_broker::{RiskLimits, RiskManager};
use set_core::config::StrategyConfig;
use set_data::{BarSource, CsvBarSource};

fn print_help() {
    println!(
        "Self-Evolving Trader (Rust) v{ver}\n\
         \n\
         用法:\n\
         \x20 set-cli                       运行自检\n\
         \x20 set-cli --version              显示版本\n\
         \x20 set-cli --help                 显示帮助\n\
         \x20 set-cli data inspect <csv>    概览 CSV K 线数据\n\
         \n\
         说明: 回测/模拟盘/实盘/GUI 子命令将在后续版本提供。",
        ver = set_core::version()
    );
}

fn cmd_data_inspect(path: &str) -> i32 {
    match CsvBarSource::new(path).load() {
        Ok(bars) => {
            println!("文件: {path}");
            println!("K 线数: {}", bars.len());
            if let (Some(first), Some(last)) = (bars.first(), bars.last()) {
                println!("起始时间(秒): {}  收盘 {}", first.time, first.close);
                println!("结束时间(秒): {}  收盘 {}", last.time, last.close);
                println!(
                    "末根 OHLC: O={} H={} L={} C={} V={}",
                    last.open, last.high, last.low, last.close, last.volume
                );
            }
            0
        }
        Err(e) => {
            eprintln!("读取失败: {e}");
            1
        }
    }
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

    // 子命令：data inspect <path>
    if args.get(1).map(|s| s.as_str()) == Some("data") {
        if args.get(2).map(|s| s.as_str()) == Some("inspect") {
            if let Some(path) = args.get(3) {
                std::process::exit(cmd_data_inspect(path));
            } else {
                eprintln!("用法: set-cli data inspect <csv>");
                std::process::exit(2);
            }
        }
        eprintln!("未知 data 子命令。支持: inspect");
        std::process::exit(2);
    }

    println!("Self-Evolving Trader (Rust) v{}", set_core::version());

    let cfg = StrategyConfig::default();
    println!(
        "config: warmup_bars={} max_bars={} atr_period={} min_tp1_atr={}",
        cfg.warmup_bars, cfg.max_bars, cfg.atr_period, cfg.min_tp1_atr
    );

    let rm = RiskManager::new(RiskLimits::default());
    println!("risk: kill_switch={}", rm.is_killed());

    println!("OK: core/broker/data/decision loaded (exchange client ready; GUI/backtest in progress)");
}
