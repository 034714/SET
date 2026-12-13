#!/usr/bin/env python3
"""SET Web 终端冒烟脚本（跨平台，仅本地模拟，不访问真实下单）。

前置：已执行 `cargo build`（debug 或 release）。
用法：
    python3 scripts/smoke.py                 # 自动找 target/debug/set-cli
    python3 scripts/smoke.py --release       # 用 release 二进制
    SET_PORT=8777 python3 scripts/smoke.py  # 指定端口

检查项：健康、终端页、本地图表库、行情路由（离线允许 502）、
实时状态/成交、手动下单、幂等去重、非法参数 400。
"""
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PORT = int(os.environ.get("SET_PORT", "0"))  # 0 = 由系统分配（这里固定回退 8799）
if PORT == 0:
    PORT = 8799
BASE = f"http://127.0.0.1:{PORT}"


def find_binary(release: bool) -> Path:
    name = "set-cli.exe" if sys.platform.startswith("win") else "set-cli"
    sub = "release" if release else "debug"
    cand = ROOT / "target" / sub / name
    if not cand.exists():
        cand = ROOT / "target" / "debug" / name
    if not cand.exists():
        sys.exit(f"未找到 {name}，请先 cargo build（期望路径 {cand}）")
    return cand


def req(method: str, path: str, body=None, timeout=10):
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    r = urllib.request.Request(BASE + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(r, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def wait_health(proc, deadline=30):
    start = time.time()
    while time.time() - start < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"服务进程提前退出，code={proc.returncode}")
        try:
            code, _ = req("GET", "/api/health", timeout=3)
            if code == 200:
                return
        except Exception:
            pass
        time.sleep(0.5)
    raise RuntimeError("等待 /api/health 超时")


def main():
    release = "--release" in sys.argv
    binary = find_binary(release)
    data_dir = tempfile.mkdtemp(prefix="set_smoke_")
    env = dict(os.environ, SET_DATA_DIR=data_dir, RUST_LOG="warn")
    proc = subprocess.Popen(
        [str(binary), "serve", "--port", str(PORT), "--no-open"],
        cwd=str(ROOT), env=env,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    failures = []
    try:
        wait_health(proc)
        print("[ok] /api/health")

        code, html = req("GET", "/terminal")
        assert code == 200 and b"lightweight-charts" in html, "终端页缺少图表库引用"
        print("[ok] /terminal 渲染（含 lightweight-charts）")

        code, js = req("GET", "/static/vendor/lightweight-charts.js")
        assert code == 200 and len(js) > 100_000, f"图表库静态资源异常 code={code} len={len(js)}"
        print(f"[ok] /static/vendor/lightweight-charts.js ({len(js)} bytes)")

        try:
            code, raw = req("GET", "/api/market/klines?exchange=binance&symbol=BTC/USDT&interval=15m&limit=50", timeout=6)
        except Exception as e:
            code, raw = 0, str(e).encode()
        if code == 200:
            bars = json.loads(raw).get("bars", [])
            assert isinstance(bars, list), "bars 不是数组"
            print(f"[ok] /api/market/klines 在线返回 {len(bars)} 根")
        elif code == 502:
            print("[warn] /api/market/klines 上游不可达（离线环境预期 502），前端将回退模拟数据")
        else:
            print(f"[warn] /api/market/klines 离线/超时（code={code}），前端将回退模拟数据")

        for path in ("/api/live/status", "/api/trades"):
            code, raw = req("GET", path)
            assert code == 200, f"{path} code={code}"
            json.loads(raw)
            print(f"[ok] {path}")

        # AI 配置持久化：初始无 key，保存后脱敏回显且不返回明文。
        code, raw = req("GET", "/api/ai/config")
        assert code == 200, f"ai/config code={code}"
        cfg0 = json.loads(raw)
        assert "api_key" not in cfg0, "配置接口不得返回明文密钥字段"
        print("[ok] GET /api/ai/config（无明文密钥）")

        code, raw = req("POST", "/api/ai/config", {
            "base_url": "https://api.example.com/v1",
            "model": "smoke-model",
            "api_key": "sk-smoke-secret-1234",
        })
        assert code == 200, f"保存 AI 配置失败 code={code} {raw[:200]}"
        saved = json.loads(raw)
        assert saved.get("has_key") is True and "sk-smoke-secret" not in raw.decode(), "密钥未脱敏"
        print("[ok] POST /api/ai/config 保存并脱敏")

        code, raw = req("GET", "/api/ai/config")
        cfg1 = json.loads(raw)
        assert cfg1.get("source") == "saved" and cfg1.get("model") == "smoke-model", "配置未持久化"
        print("[ok] AI 配置已落盘（source=saved）")

        code, raw = req("GET", "/api/ai/history?limit=10")
        assert code == 200 and isinstance(json.loads(raw).get("items"), list), "历史接口异常"
        print("[ok] GET /api/ai/history")

        code, _ = req("POST", "/api/ai/analyze", {
            "symbol": "BTCUSDT", "interval": "15m",
            "bars": [{"time": 1, "open": 1, "high": 1, "low": 1, "close": 1, "volume": 1}],
        })
        assert code == 400, f"K 线不足应返回 400，实际 {code}"
        print("[ok] /api/ai/analyze K 线不足返回 400")

        code, _ = req("POST", "/api/ai/history/clear")
        assert code == 200, "清空历史失败"
        print("[ok] POST /api/ai/history/clear")

        cid = f"smoke-{int(time.time()*1000)}"
        order = {
            "symbol": "BTCUSDT", "side": "long", "kind": "limit",
            "qty": 0.1, "entry": 60000.0, "sl": 59000.0, "tp1": 61500.0,
            "client_order_id": cid,
        }
        code, raw = req("POST", "/api/orders/manual", order)
        assert code == 200, f"首次下单失败 code={code} {raw[:200]}"
        first = json.loads(raw)
        oid = first["record"]["order_id"]
        print(f"[ok] 首次模拟下单 order_id={oid}")

        code, raw = req("POST", "/api/orders/manual", order)
        assert code == 200, f"重复下单应被幂等拦截 code={code}"
        second = json.loads(raw)
        assert second.get("duplicate") is True, "未标记 duplicate"
        assert second["record"]["order_id"] == oid, "幂等返回的订单号不一致"
        print("[ok] 相同 client_order_id 重复提交被拦截（幂等）")

        bad = dict(order, qty=0)
        code, _ = req("POST", "/api/orders/manual", bad)
        assert code == 400, f"非法数量应返回 400，实际 {code}"
        print("[ok] 非法参数返回 400")

        # ---- 风控：熔断 / 单笔限额 / 恢复 ----
        code, raw = req("GET", "/api/risk")
        assert code == 200 and "limits" in json.loads(raw), "GET /api/risk 异常"
        print("[ok] GET /api/risk 返回限额与开关")

        code, _ = req("POST", "/api/risk", {"kill_switch": True})
        assert code == 200, "开启熔断失败"
        blocked = dict(order, client_order_id=f"smoke-kill-{int(time.time()*1000)}")
        code, raw = req("POST", "/api/orders/manual", blocked)
        assert code == 403, f"熔断开启时应返回 403，实际 {code}"
        assert json.loads(raw).get("risk_blocked") is True, "熔断拦截未标记 risk_blocked"
        print("[ok] 一键熔断拦截新开仓（403）")

        code, _ = req("POST", "/api/risk", {"kill_switch": False, "max_order_notional": 1.0})
        assert code == 200, "恢复熔断/设置限额失败"
        blocked2 = dict(order, client_order_id=f"smoke-limit-{int(time.time()*1000)}")
        code, raw = req("POST", "/api/orders/manual", blocked2)
        assert code == 403, f"超单笔限额应返回 403，实际 {code}"
        assert b"OrderNotionalTooLarge" in raw, "未命中单笔限额错误"
        print("[ok] 单笔名义限额拦截（403）")

        code, _ = req("POST", "/api/risk", {
            "kill_switch": False, "enabled": True,
            "max_order_notional": 1_000_000.0, "max_position_notional": 1_000_000.0,
            "max_daily_loss": 1_000_000.0,
        })
        assert code == 200, "恢复风控失败"
        ok_order = dict(order, client_order_id=f"smoke-resume-{int(time.time()*1000)}")
        code, raw = req("POST", "/api/orders/manual", ok_order)
        assert code == 200, f"解除风控后应可下单，实际 {code}"
        oid2 = json.loads(raw)["record"]["order_id"]
        print("[ok] 解除熔断/限额后恢复下单")

        # ---- 改单：拖拽止损/止盈的后端落点 ----
        code, raw = req("POST", f"/api/trades/{oid}/amend",
                        {"sl": 59500.0, "tp1": 62000.0})
        assert code == 200, f"改单失败 code={code} {raw[:200]}"
        rec = json.loads(raw)["record"]
        assert rec["sl"] == 59500.0 and rec["tp1"] == 62000.0, "改单未生效"
        print("[ok] 改止损/止盈生效（amend）")

        code, _ = req("POST", f"/api/trades/{oid}/amend", {"sl": -1.0})
        assert code == 400, f"负价改单应 400，实际 {code}"
        code, _ = req("POST", "/api/trades/999999/amend", {"sl": 1.0})
        assert code == 404, f"不存在订单改单应 404，实际 {code}"
        print("[ok] 改单非法价格/不存在订单返回 400/404")

        # ---- 手动平仓：净R 与重复平仓 ----
        code, raw = req("POST", f"/api/trades/{oid}/close", {"exit_price": 61000.0})
        assert code == 200, f"平仓失败 code={code} {raw[:200]}"
        closed = json.loads(raw)["record"]
        # sl 已改为 59500，风险=500；(61000-60000)/500 = +2R
        assert closed["net_r"] is not None and abs(closed["net_r"] - 2.0) < 1e-9, \
            f"平仓净R异常: {closed.get('net_r')}"
        assert closed["closed_time"] is not None, "平仓时间未写入"
        print("[ok] 手动平仓并按初始风险计算净R（+2R）")

        code, _ = req("POST", f"/api/trades/{oid}/close", {"exit_price": 61100.0})
        assert code == 409, f"重复平仓应 409，实际 {code}"
        code, _ = req("POST", "/api/trades/999999/close", {"exit_price": 1.0})
        assert code == 404, f"不存在订单平仓应 404，实际 {code}"
        # 无出场价且实时模拟未运行 -> 400
        code, _ = req("POST", f"/api/trades/{oid2}/close", {})
        assert code == 400, f"缺出场价且无最新价应 400，实际 {code}"
        # 显式价格平掉第二笔，避免残留
        req("POST", f"/api/trades/{oid2}/close", {"exit_price": 60000.0})
        print("[ok] 重复平仓 409 / 不存在 404 / 缺价 400")

    except AssertionError as e:
        failures.append(str(e))
    except Exception as e:
        failures.append(f"异常: {e}")
    finally:
        proc.terminate()
        try:
            out, _ = proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            out = ""
        if failures:
            print("\n=== 冒烟失败 ===")
            for f in failures:
                print(" -", f)
            if out:
                print("--- 服务日志尾部 ---\n" + "\n".join(out.splitlines()[-20:]))
            sys.exit(1)
        print("\n全部冒烟检查通过。")


if __name__ == "__main__":
    main()
