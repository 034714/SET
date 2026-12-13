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

use std::path::PathBuf;

use set_broker::{RiskLimits, RiskManager};
use set_core::config::StrategyConfig;
use set_data::{BarSource, CsvBarSource};
use set_engine::{BacktestRunner, EngineConfig};

fn print_help() {
    println!(
        "Self-Evolving Trader (Rust) v{ver}\n\
         \n\
         用法:\n\
         \x20 set-cli                       运行自检\n\
         \x20 set-cli --version              显示版本\n\
         \x20 set-cli --help                 显示帮助\n\
         \x20 set-cli serve [--port 8777] [--data-dir DIR] [--no-open]\n\
         \x20 set-cli backtest <csv> [--qty 0.1] [--fast 9] [--slow 21]\n\
         \x20 set-cli fetch <binance|bybit|okx> <BTC/USDT> <15m> [limit]\n\
         \x20 set-cli data inspect <csv>    概览 CSV K 线数据\n\
         \n\
         serve 启动本地 Web 控制台（经验卡/交易日志/手动记录/模式设置）。\n\
         backtest 用 EMA 基线策略逐根回测并打印结果（非 AI 决策）。\n\
         说明: AI 决策/实盘下单/原生 GUI 将在后续版本提供。",
        ver = set_core::version()
    );
}

fn default_data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("SET_DATA_DIR") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("SET");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".set");
    }
    PathBuf::from("set_data")
}

#[cfg(windows)]
fn open_url(url: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .status();
}

#[cfg(not(windows))]
fn open_url(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(url).status();
}

fn open_browser(url: &str) {
    let url = url.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        open_url(&url);
    });
}

fn cmd_backtest(path: &str, args: &[String]) -> i32 {
    let mut qty = 0.1f64;
    let mut fast = 9usize;
    let mut slow = 21usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--qty" if i + 1 < args.len() => {
                qty = args[i + 1].parse().unwrap_or(0.1);
                i += 2;
            }
            "--fast" if i + 1 < args.len() => {
                fast = args[i + 1].parse().unwrap_or(9);
                i += 2;
            }
            "--slow" if i + 1 < args.len() => {
                slow = args[i + 1].parse().unwrap_or(21);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let bars = match CsvBarSource::new(path).load() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("读取数据失败: {e}");
            return 1;
        }
    };
    let need = slow + 2;
    if bars.len() < need {
        eprintln!("K 线不足（需要至少 {need} 根），当前 {} 根", bars.len());
        return 2;
    }

    let cfg = EngineConfig {
        qty,
        fast,
        slow,
        ..EngineConfig::default()
    };
    let result = BacktestRunner::new(cfg).run(&bars);

    println!("=== 回测结果（EMA 金叉/死叉基线，非 AI 决策）===");
    println!(
        "K 线: {}  信号: {}  平仓: {}",
        result.bars, result.signals, result.closed
    );
    println!(
        "胜率: {:.1}%  累计净 R: {:.2}  平均: {:.2}R",
        result.win_rate * 100.0,
        result.total_net_r,
        if result.closed > 0 {
            result.total_net_r / result.closed as f64
        } else {
            0.0
        }
    );
    println!(
        "生成经验卡: {} 张（Web 端回测会自动入库）",
        result.cards.len()
    );
    println!("--- 最近 10 笔 ---");
    for r in result.records.iter().rev().take(10) {
        println!(
            "#{:<3} {:<5} 入场 {:.2} SL {:.2} TP1 {:.2} TP2 {:.2} 结果 {:<6} 净R {:+.2}",
            r.order_id,
            if r.side == set_broker::Side::Long {
                "多"
            } else {
                "空"
            },
            r.entry,
            r.sl,
            r.tp1,
            r.tp2,
            r.outcome.as_deref().unwrap_or("-"),
            r.net_r.unwrap_or(0.0)
        );
    }
    0
}

fn cmd_serve(args: &[String]) -> i32 {
    let mut port = 8777u16;
    let mut data_dir = default_data_dir();
    let mut open = true;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse().unwrap_or(8777);
                i += 2;
            }
            "--data-dir" if i + 1 < args.len() => {
                data_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--no-open" => {
                open = false;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    let addr = format!("127.0.0.1:{port}");
    println!("SET 数据目录: {}", data_dir.display());
    if open {
        open_browser(&format!("http://{addr}"));
    }
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("启动运行时失败: {e}");
            return 1;
        }
    };
    match rt.block_on(set_web::serve(data_dir, &addr)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("服务启动失败: {e}");
            1
        }
    }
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

fn cmd_fetch(exchange: &str, symbol: &str, interval: &str, limit: u32) -> i32 {
    use set_exchange::{ExchangeId, MarketData, MarketSource, Symbol};

    let id = match ExchangeId::from_str(exchange) {
        Some(id) => id,
        None => {
            eprintln!("不支持的交易所: {exchange}（可选 binance/bybit/okx）");
            return 2;
        }
    };
    let sym = match Symbol::parse(symbol) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("交易对格式错误: {e}");
            return 2;
        }
    };

    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("启动运行时失败: {e}");
            return 1;
        }
    };
    rt.block_on(async {
        let source = match MarketSource::from_id(id) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("行情源初始化失败: {e}");
                return 1;
            }
        };
        match source.last_price(&sym).await {
            Ok(p) => println!("{exchange} {}/{} 最新价: {p}", sym.base, sym.quote),
            Err(e) => eprintln!("最新价获取失败: {e}"),
        }
        match source.klines(&sym, interval, limit).await {
            Ok(bars) => {
                println!(
                    "K 线 {interval} 共 {} 根（按时间升序，显示最后 5 根）:",
                    bars.len()
                );
                for b in bars
                    .iter()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    println!(
                        "  t={} O={:.2} H={:.2} L={:.2} C={:.2} V={:.2}",
                        b.time, b.open, b.high, b.low, b.close, b.volume
                    );
                }
                0
            }
            Err(e) => {
                eprintln!("K 线获取失败: {e}");
                1
            }
        }
    })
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

    // 子命令：serve（本地 Web 控制台）
    if args.get(1).map(|s| s.as_str()) == Some("serve") {
        std::process::exit(cmd_serve(&args[2..]));
    }

    // 子命令：backtest <csv>
    if args.get(1).map(|s| s.as_str()) == Some("backtest") {
        if let Some(path) = args.get(2) {
            std::process::exit(cmd_backtest(path, &args[3..]));
        } else {
            eprintln!("用法: set-cli backtest <csv> [--qty 0.1] [--fast 9] [--slow 21]");
            std::process::exit(2);
        }
    }

    // 子命令：fetch <exchange> <symbol> <interval> [limit]
    if args.get(1).map(|s| s.as_str()) == Some("fetch") {
        let exchange = args.get(2).map(|s| s.as_str()).unwrap_or("binance");
        let symbol = args.get(3).map(|s| s.as_str()).unwrap_or("BTC/USDT");
        let interval = args.get(4).map(|s| s.as_str()).unwrap_or("15m");
        let limit = args
            .get(5)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(20);
        std::process::exit(cmd_fetch(exchange, symbol, interval, limit));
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

    println!(
        "OK: core/broker/data/decision loaded (exchange client ready; GUI/backtest in progress)"
    );
}
