#!/usr/bin/env python3
"""把 SET 的 parquet K 线数据转换为 CSV，供 Rust 版 set-cli / set-data 读取。

用法:
    python tools/parquet_to_csv.py 输入.parquet [输出.csv]

说明:
- 默认保留 time/open/high/low/close/tick_volume 列（若存在），其余列也会保留。
- 按 time 升序排序；时间戳是秒还是毫秒由 Rust 读取端自动识别。
- 不修改原始 parquet。

依赖: pandas、pyarrow（见 requirements.txt / requirements-optional.txt）。
"""
from __future__ import annotations

import argparse
import sys
from pathlib import Path

import pandas as pd

PREFERRED = ["time", "open", "high", "low", "close", "tick_volume"]


def convert(src: Path, dst: Path) -> None:
    df = pd.read_parquet(src)
    if df.empty:
        raise SystemExit(f"警告: {src} 为空，仍会写出空 CSV（含表头）")

    if "time" in df.columns:
        df = df.sort_values("time")

    cols = [c for c in PREFERRED if c in df.columns]
    cols += [c for c in df.columns if c not in cols]
    df = df[cols]

    dst.parent.mkdir(parents=True, exist_ok=True)
    df.to_csv(dst, index=False)
    print(f"已转换 {len(df)} 行 -> {dst}")
    print(f"列: {list(df.columns)}")
    if "time" in df.columns:
        print(f"时间范围: {df['time'].iloc[0]} ~ {df['time'].iloc[-1]}")


def main() -> int:
    ap = argparse.ArgumentParser(description="SET parquet -> CSV 转换")
    ap.add_argument("input", type=Path, help="输入 .parquet 路径")
    ap.add_argument("output", type=Path, nargs="?", help="输出 .csv 路径（默认与输入同名）")
    args = ap.parse_args()

    if not args.input.exists():
        print(f"找不到文件: {args.input}", file=sys.stderr)
        return 1

    dst = args.output or args.input.with_suffix(".csv")
    convert(args.input, dst)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
