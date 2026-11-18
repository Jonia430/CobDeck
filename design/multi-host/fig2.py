#!/usr/bin/env python3
"""Context-menu and confirmation mockup for the multi-host proposal.

Host row:  新建工作区… / 断开连接 / 关闭全部… / ─ / 在新窗口打开…
Workspace: 显示终端 / 关闭工作区…
Dialog:    the destructive action is always confirmed a second time.
"""

import os
import sys

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "shell-redesign"))

from mock import (  # noqa: E402
    ACCENT,
    B,
    BG,
    BORDER,
    DANGER,
    DANGER_BG,
    DIM,
    FAINT,
    HOVER,
    MUTED,
    PANEL,
    PANEL_ALT,
    QUIET,
    SEP,
    T2,
    TEXT,
    WARN,
    est_w,
)

ROW = 26.0
STEP = 28.0
MONO = "'Cascadia Mono','Consolas','Microsoft YaHei',monospace"


def caret(b, x, y, down, color=MUTED):
    if down:
        b.add(
            f'<path d="M{x - 3.6:.2f} {y - 1.6:.2f} L{x + 3.6:.2f} {y - 1.6:.2f} '
            f'L{x:.2f} {y + 2.4:.2f} Z" fill="{color}"/>'
        )
    else:
        b.add(
            f'<path d="M{x - 2.2:.2f} {y - 3.6:.2f} L{x + 1.8:.2f} {y:.2f} '
            f'L{x - 2.2:.2f} {y + 3.6:.2f} Z" fill="{color}"/>'
        )


def sidebar_fragment(b, x, y, w, rows, hover_index):
    """rows: (kind, text, extra) with kind in host / ws."""
    h = len(rows) * STEP + 8
    b.rect(x, y, w, h, PANEL, rx=3, stroke=BORDER, sw=1)
    cy = y + 4
    for i, (kind, text, extra) in enumerate(rows):
        if i == hover_index:
            b.rect(x + 6, cy, w - 12, ROW, HOVER, rx=3)
        if kind == "host":
            caret(b, x + 14, cy + ROW / 2, True)
            b.mid(x + 24, cy + ROW / 2, text, 11.5, T2, 600, family=MONO)
            if extra:
                b.mid(x + w - 12, cy + ROW / 2, extra, 10, DIM, 400, "end")
        elif kind == "hostoff":
            b.mid(x + 24, cy + ROW / 2, text, 11.5, MUTED, 600, family=MONO)
            b.mid(x + w - 12, cy + ROW / 2, extra, 10, DIM, 400, "end")
        else:
            b.circle(x + 30, cy + ROW / 2, 3, extra if isinstance(extra, str) else WARN)
            b.mid(x + 42, cy + ROW / 2, text, 13, T2)
        cy += STEP
    return h


def menu(b, x, y, w, items):
    h = 8.0
    for kind, label in items:
        h += 8 if kind == "sep" else 28
    b.rect(x + 2, y + 3, w, h, BG, rx=6, op=0.45)
    b.rect(x, y, w, h, PANEL_ALT, rx=6, stroke=BORDER, sw=1)
    iy = y + 4
    for kind, label in items:
        if kind == "sep":
            b.rect(x + 10, iy + 3.5, w - 20, 1, SEP)
            iy += 8
            continue
        color = DANGER if kind == "danger" else T2
        b.mid(x + 12, iy + 14, label, 12.5, color)
        iy += 28
    return h


def dialog(b, x, y, w, title, lines, danger_label):
    h = 64 + 18 * len(lines) + 56
    b.rect(x, y, w, h, PANEL_ALT, rx=10, stroke=BORDER, sw=1)
    b.text(x + 20, y + 30, title, 14.5, TEXT, 600)
    for i, line in enumerate(lines):
        b.text(x + 20, y + 54 + i * 18, line, 11.5, MUTED)
    by = y + h - 46
    bw = 64.0
    b.rect(x + w - 20 - bw, by, bw, 30, "none", rx=6, stroke=BORDER, sw=1)
    b.mid(x + w - 20 - bw / 2, by + 15, "取消", 11.5, T2, 400, "middle")
    dw = 12 + est_w(danger_label, 11.5) + 12
    b.rect(x + w - 20 - bw - 8 - dw, by, dw, 30, DANGER_BG, rx=6, stroke=DANGER, sw=1)
    b.mid(x + w - 20 - bw - 8 - dw / 2, by + 15, danger_label, 11.5, DANGER, 600, "middle")
    return h


def fig():
    W, H = 1200, 640
    b = B(W, H, BG)
    b.text(40, 50, "右键菜单与二次确认", 20, TEXT, 600)
    b.text(
        40,
        76,
        "行上不再有任何常驻按钮：关闭 / 断开都从右键菜单进，并且都要再确认一次。",
        12,
        MUTED,
    )

    # --- host menu ---
    b.text(40, 116, "主机行右键", 12.5, TEXT, 600)
    rows = [
        ("host", "10.0.0.24", "3"),
        ("ws", "cob-deck", WARN),
        ("ws", "cob-site", WARN),
    ]
    sidebar_fragment(b, 40, 130, 248, rows, 0)
    menu(
        b,
        300,
        150,
        200,
        [
            ("item", "新建工作区…"),
            ("item", "断开连接"),
            ("item", "关闭全部…"),
            ("sep", ""),
            ("item", "在新窗口打开…"),
        ],
    )

    # --- workspace menu ---
    b.text(40, 372, "工作区行右键", 12.5, TEXT, 600)
    rows = [
        ("host", "10.0.0.24", "3"),
        ("ws", "cob-deck", WARN),
        ("ws", "cob-site", WARN),
    ]
    sidebar_fragment(b, 40, 386, 248, rows, 1)
    menu(b, 300, 420, 190, [("item", "显示终端"), ("danger", "关闭工作区…")])

    # --- confirmation dialog ---
    b.text(620, 116, "二次确认（示例：断开连接）", 12.5, TEXT, 600)
    dialog(
        b,
        620,
        130,
        520,
        "断开 10.0.0.24？",
        [
            "这台主机上的 3 个会话会被结束（包括正在运行的 Agent）。",
            "工作区会保留在侧栏，点主机行可以重新连接。",
        ],
        "断开连接",
    )
    b.text(620, 300, "关闭全部 / 关闭工作区 / 移到新窗口 也各有一个确认弹窗。", 11, DIM)
    b.text(
        620,
        318,
        "有未保存的编辑器时仍按现有规则拒绝（数据保护，不提供强制丢弃）。",
        11,
        DIM,
    )

    b.text(
        40,
        H - 44,
        "菜单项顺序固定：先“新建”，再“断开 / 关闭”，危险项在最下面或单独一组；危险项一律用 danger 色。",
        11.5,
        T2,
    )
    b.text(W - 40, H - 16, "示意图（非应用截图）", 10.5, FAINT, 400, "end")

    path = os.path.join(HERE, "fig2-context-menus.svg")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(b.svg())
    print("wrote", path)


if __name__ == "__main__":
    fig()
