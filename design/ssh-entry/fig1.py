#!/usr/bin/env python3
"""Entry-point figure for the SSH-trigger change.

    +  (workspace header)  -> menu: 新建工作区… / SSH 连接…
    blank area right-click -> the same menu
    rail ⇄ SSH             -> unchanged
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
    DIM,
    FAINT,
    HOVER,
    MUTED,
    PANEL,
    PANEL_ALT,
    QUIET,
    SEL,
    SEP,
    T2,
    TEXT,
    WARN,
    est_w,
)

ROW = 26.0
STEP = 28.0
SIDEBAR_W = 248.0
HEADER = 34.0


def menu(b, x, y, w, labels):
    h = 8 + 28 * len(labels)
    b.rect(x + 2, y + 3, w, h, BG, rx=6, op=0.45)
    b.rect(x, y, w, h, PANEL_ALT, rx=6, stroke=BORDER, sw=1)
    for i, label in enumerate(labels):
        b.mid(x + 12, y + 4 + i * 28 + 14, label, 12.5, T2)
    return h


def row(b, y, name, attention, tone, active, count):
    b.rect(8, y, SIDEBAR_W - 16, ROW, SEL if active else "none", rx=3)
    b.circle(20, y + ROW / 2, 3, tone)
    b.mid(32, y + ROW / 2, name, 13, TEXT if active else T2)
    if attention:
        b.rect(SIDEBAR_W - 18 - 17, y + (ROW - 16) / 2, 17, 16, tone, rx=8)
        b.mid(SIDEBAR_W - 18 - 8.5, y + ROW / 2, str(attention), 10.5, BG, 600, "middle")
    else:
        b.mid(SIDEBAR_W - 18, y + ROW / 2, str(count), 11, DIM, 400, "end")


def fig():
    W, H = 1100, 560
    b = B(W, H, BG)
    b.text(40, 50, "SSH 的入口：+ 菜单 / 空白处右键", 19, TEXT, 600)
    b.text(
        40,
        76,
        "两个侧栏入口，同一条 SSH 流程；+ 不再直接弹「添加工作区」对话框。图标栏的 ⇄ SSH 已删除。",
        12,
        MUTED,
    )

    sx, sy, h = 40.0, 116.0, 340.0
    b.rect(sx, sy, SIDEBAR_W, h, PANEL, rx=3, stroke=BORDER, sw=1)
    b.group(f"translate({sx},{sy})")
    b.mid(20, HEADER / 2, "工作区", 11, FAINT, 600, ls="0.08em")
    b.circle(188, HEADER / 2, 3, WARN)
    b.mid(196, HEADER / 2, "4", 11, WARN, 600)
    # the "+" that now opens a menu
    b.rect(218, 7, 22, 20, HOVER, rx=3, stroke=BORDER, sw=1)
    b.mid(229, 16, "+", 15, TEXT, 400, "middle")
    b.rect(0, HEADER - 1, SIDEBAR_W, 1, SEP)

    y = HEADER + 4
    row(b, y, "cob-deck", 2, DANGER, True, 4); y += STEP
    row(b, y, "cob-site", 1, WARN, False, 3); y += STEP
    row(b, y, "infra-notes", 0, ACCENT, False, 3); y += STEP

    # blank hit area
    blank_top = y + 8
    b.rect(8, blank_top, SIDEBAR_W - 16, h - blank_top - 8, "none", rx=3,
           stroke=SEP, sw=1)
    b.mid(124, blank_top + 24, "空白区：右键 = 同一菜单", 10, DIM, 400, "middle")

    # cursor in the blank area
    cx, cy = 150.0, blank_top + 60
    b.add(
        f'<path d="M{cx} {cy} L{cx} {cy + 15} L{cx + 4.5} {cy + 11} L{cx + 8} {cy + 17} '
        f'L{cx + 11} {cy + 15.5} L{cx + 7.5} {cy + 9.5} L{cx + 12} {cy + 9} Z" '
        f'fill="{TEXT}" stroke="{BG}" stroke-width="1"/>'
    )
    b.end()

    # menu anchored to "+"
    mx, my = 344.0, sy + 40
    b.line(sx + 240, sy + 17, mx - 6, my + 14, "#2b394a", 1, dash="3 3")
    menu(b, mx, my, 190, ["新建工作区…", "SSH 连接…"])

    # menu at the blank area
    mx2, my2 = 344.0, sy + blank_top + 96
    b.line(sx + cx + 14, sy + cy + 14, mx2 - 6, my2 + 16, "#2b394a", 1, dash="3 3")
    menu(b, mx2, my2, 190, ["新建工作区…", "SSH 连接…"])

    # notes
    nx = 600.0
    notes = [
        ("① 点 `+`", [
            "先弹菜单（新建工作区… / SSH 连接…），不再直接打开对话框。",
            "点空白处、按 Esc 关闭；菜单沿用现有 context menu 的键盘行为。",
        ]),
        ("② 空白处右键", [
            "同一个菜单，位置跟随光标；靠近屏幕边缘自动夹取。",
            "在「工作区行」上右键仍然是行菜单（显示终端 / 关闭工作区），两者不混。",
        ]),
        ("③ 侧栏收起时", [
            "两个侧栏入口都不可见 —— 走命令面板的「SSH 连接」，",
            "或给它配一个默认快捷键（Ctrl+Shift+S 当前空闲）。",
        ]),
    ]
    ny = sy + 10
    for title, lines in notes:
        b.text(nx, ny, title, 12.5, TEXT, 600)
        for i, line in enumerate(lines):
            b.text(nx, ny + 18 + i * 16, line, 11, MUTED)
        ny += 30 + len(lines) * 16 + 14

    b.text(
        40,
        H - 34,
        "多主机窗口里：「新建工作区…」作用在当前工作区所属的那台主机；「SSH 连接…」连上的主机按设置并入当前窗口或新开窗口。图标栏底部现在只有 ⚙ 设置。",
        11.5,
        T2,
    )
    b.text(W - 40, H - 14, "示意图（非应用截图）", 10.5, FAINT, 400, "end")

    path = os.path.join(HERE, "fig1-entry.svg")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(b.svg())
    print("wrote", path)


if __name__ == "__main__":
    fig()
