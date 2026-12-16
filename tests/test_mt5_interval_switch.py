import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from sim import config as C
from web import live, markets


class MultiMarketMT5SwitchTests(unittest.TestCase):
    def _make_manager(self, tmp: Path, *, source="mt5", symbol="XAUUSD", interval="5m"):
        single = tmp / ".live_settings.json"
        single.write_text(
            json.dumps(dict(source=source, symbol=symbol, interval=interval)),
            encoding="utf-8",
        )
        return markets.MarketManager(tmp / ".multi_settings.json", single_settings_path=single)

    def test_mt5_interval_switch_updates_target_and_checks_new_interval_collision(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            with (
                patch.object(live, "LIVE_EP_DIR", tmp / "episodes"),
                patch.object(live, "LIVE_CARDS_DIR", tmp / "cards"),
                patch.object(live.LiveEngine, "start", Mock()),
                patch.object(live.LiveEngine, "stop", Mock()),
                patch.object(live.MT5, "cached_symbol", side_effect=lambda s: f"{s}m" if s == "XAUUSD" else s),
            ):
                m = self._make_manager(tmp, source="mt5", symbol="XAUUSD", interval="5m")
                res = m.set_config({"interval": "1h"})
                self.assertTrue(res["ok"])
                self.assertEqual(res["config"]["interval"], "1h")
                self.assertEqual(markets._target(m.engines["m1"]), ("mt5", "XAUUSDm", "1h"))

                # switch_only (/api/switch) 同样保留新周期
                res2 = m.set_config({"interval": "4h"}, switch_only=True)
                self.assertTrue(res2["ok"])
                self.assertEqual(markets._target(m.engines["m1"]), ("mt5", "XAUUSDm", "4h"))

                # 新增另一路 MT5 XAUUSD 15m，尝试把 m1 切到冲突的新周期 15m 时应拦截
                added = m.add({"source": "mt5", "symbols": ["XAUUSD"], "intervals": ["15m"]})
                self.assertTrue(added["ok"])
                self.assertTrue(m.select("m1")["ok"])
                conflict = m.set_config({"interval": "15m"})
                self.assertFalse(conflict["ok"])
                self.assertEqual(markets._target(m.engines["m1"]), ("mt5", "XAUUSDm", "4h"))

    def test_switch_from_binance_to_mt5_with_new_interval_keeps_new_interval(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            with (
                patch.object(live, "LIVE_EP_DIR", tmp / "episodes"),
                patch.object(live, "LIVE_CARDS_DIR", tmp / "cards"),
                patch.object(live.LiveEngine, "start", Mock()),
                patch.object(live.LiveEngine, "stop", Mock()),
                patch.object(live.MT5, "cached_symbol", side_effect=lambda s: s),
            ):
                m = self._make_manager(tmp, source="binance_spot", symbol="BTCUSDT", interval="15m")
                res = m.set_config({"source": "mt5", "symbol": "XAUUSD", "interval": "1h"})
                self.assertTrue(res["ok"])
                self.assertEqual(res["config"]["source"], "mt5")
                self.assertEqual(res["config"]["interval"], "1h")
                self.assertFalse(m.engines["m1"].heat_ai_on)
                self.assertEqual(markets._target(m.engines["m1"]), ("mt5", "XAUUSD", "1h"))


if __name__ == "__main__":
    unittest.main()
