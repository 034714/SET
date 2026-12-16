import math
import time
import unittest
import pandas as pd

from sim.prompt import bars_to_text, fmt_vol
from sim.cards import _bars_text, structure_text
from web.heat import HeatFeed


class VolumeFormatTests(unittest.TestCase):
    def test_fmt_vol_preserves_small_fractional_volumes(self):
        self.assertEqual(fmt_vol(None), "-")
        self.assertEqual(fmt_vol(float("nan")), "-")
        self.assertEqual(fmt_vol(float("inf")), "-")
        self.assertEqual(fmt_vol(0.0), "0")
        self.assertEqual(fmt_vol(-0.0), "0")
        self.assertEqual(fmt_vol(0.00456), "0.0046")
        self.assertEqual(fmt_vol(0.0099), "0.0099")
        self.assertEqual(fmt_vol(0.278), "0.28")
        self.assertEqual(fmt_vol(0.5), "0.5")
        self.assertEqual(fmt_vol(1.0), "1")
        self.assertEqual(fmt_vol(2.4938), "2.49")
        self.assertEqual(fmt_vol(9.999), "10")
        self.assertEqual(fmt_vol(10.4), "10")
        self.assertEqual(fmt_vol(103.6687), "104")

    def test_bars_and_card_text_do_not_round_small_volume_to_zero(self):
        df = pd.DataFrame([
            {"open": 3663.30, "high": 3663.47, "low": 3663.30, "close": 3663.47, "ema20": 3664.10, "tick_volume": 0.278},
            {"open": 3663.47, "high": 3664.49, "low": 3663.47, "close": 3663.99, "ema20": 3664.08, "tick_volume": 3.0},
            {"open": 3663.99, "high": 3665.29, "low": 3663.82, "close": 3665.28, "ema20": 3664.20, "tick_volume": 0.0045},
            {"open": 3665.28, "high": 3665.46, "low": 3664.89, "close": 3665.45, "ema20": 3664.32, "tick_volume": 20.99},
            {"open": 3665.45, "high": 3665.45, "low": 3665.45, "close": 3665.45, "ema20": 3664.40, "tick_volume": 0.0},
            {"open": 3665.45, "high": 3665.50, "low": 3665.40, "close": 3665.48, "ema20": 3664.45, "tick_volume": math.nan},
        ])

        lines = bars_to_text(df).splitlines()
        self.assertTrue(lines[1].endswith(" 0.28"))
        self.assertTrue(lines[2].endswith(" 3"))
        self.assertTrue(lines[3].endswith(" 0.0045"))
        self.assertTrue(lines[4].endswith(" 21"))
        self.assertTrue(lines[5].endswith(" 0"))
        self.assertTrue(lines[6].endswith(" -"))

        card_bars = _bars_text(df).split(";")
        self.assertTrue(card_bars[0].endswith(",0.28"))
        self.assertTrue(card_bars[1].endswith(",3"))
        self.assertTrue(card_bars[2].endswith(",0.0045"))
        self.assertTrue(card_bars[3].endswith(",21"))
        self.assertTrue(card_bars[4].endswith(",0"))
        self.assertTrue(card_bars[5].endswith(",-"))

        low_vol_df = pd.DataFrame([
            {"open": 3663.0 + i * 0.1, "high": 3664.0 + i * 0.1, "low": 3662.5 + i * 0.1,
             "close": 3663.5 + i * 0.1, "ema20": 3663.2 + i * 0.1, "tick_volume": 0.25 if i % 2 == 0 else 0.35}
            for i in range(10)
        ])
        self.assertIn("量: 均量0.3", structure_text(low_vol_df, n_total=20))

    def test_heat_walls_text_does_not_round_small_qty_to_zero(self):
        hf = HeatFeed(None)
        hf.bin = 1.0
        m = int(time.time() // 60) * 60
        hf.minutes = {
            m: {
                3660: [0.05, 0.0, 1],
                3661: [0.05, 0.0, 1],
                3662: [0.35, 0.0, 1],
                3663: [0.05, 0.0, 1],
                3664: [0.05, 0.0, 1],
                3666: [0.0, 0.05, 1],
                3667: [0.0, 0.05, 1],
                3668: [0.0, 0.42, 1],
                3669: [0.0, 0.05, 1],
                3670: [0.0, 0.05, 1],
            }
        }
        txt = hf._wall_text(price=3665.0, atr=5.0)
        self.assertIn("量0.35", txt)
        self.assertIn("量0.42", txt)
        self.assertIn("买0.55/卖0.62", txt)
        self.assertNotIn("量0，", txt)


if __name__ == "__main__":
    unittest.main()
