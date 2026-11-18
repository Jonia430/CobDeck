#!/usr/bin/env python3
"""Selection style: before (accent bar + teal wash) vs after (neutral chip).

The "crescent" is kit::row's 2px accent left border clipped by the row's 4px
radius; the after state drops the border and uses a neutral strong fill.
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
    MUTED,
    PANEL,
    QUIET,
    SEP,
    T2,
    TEXT,
    WARN,
)

ROW = 26.0
STEP = 28.0
W = 248.0
HEADER = 34.0
SPLIT = 8.0
SESS_HEADER = 28.0

TEAL_SEL = "#1f3e43"   # theme.selected: mix(panel, accent, 0.18)
NEUTRAL_SEL = "#272e39"  # theme.hover_strong: mix(panel, text, 0.105)

WORKSPACES = [
    ("cob-deck", 2, DANGER, 4, True),
    ("cob-site", 1, WARN, 3, False),
    ("infra-notes", 0, ACCENT, 3, False),
    ("sandbox", 1, DANGER, 1, False),
]
SESSIONS = [
    ("1", "侧栏拆分 + 状态聚合", "Claude", "#d97757", WARN, True, True),
    ("2", "SSH 重连超时排查", "Codex", "#9ae6b4", ACCENT, False, False),
    ("3", "评审 PR #412", "Gemini", "#7cc4ff", DANGER, True, False),
    ("4", "重命名 pane header", "Codex", "#9ae6b4", QUIET, False, False),
]


def crescent(b, x, y, w, h, clip_id):
    """The current kit::row selection: 2px accent border clipped by a 4px radius."""
    b.add(
        f'<clipPath id="{clip_id}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="4"/></clipPath>'
    )
    b.add(
        f'<g clip-path="url(#{clip_id})"><rect x="{x}" y="{y}" width="2" height="{h}" '
        f'fill="{ACCENT}"/></g>'
    )


def row(b, x, y, w, name, attention, tone, selected, count, teal, clip_id):
    if selected:
        b.rect(x, y, w, ROW, TEAL_SEL if teal else NEUTRAL_SEL, rx=4)
        if teal:
            crescent(b, x, y, w, ROW, clip_id)
    b.circle(x + 12, y + ROW / 2, 3, tone)
    b.mid(x + 24, y + ROW / 2, name, 13, TEXT if selected else T2)
    if attention:
        b.rect(x + w - 17, y + (ROW - 16) / 2, 17, 16, tone, rx=8)
        b.mid(x + w - 8.5, y + ROW / 2, str(attention), 10.5, BG, 600, "middle")
    else:
        b.mid(x + w, y + ROW / 2, str(count), 11, DIM, 400, "end")


def session_row(b, x, y, w, tab, title, tag, tag_color, status, attention, selected, teal, clip_id):
    if selected:
        b.rect(x, y, w, ROW, TEAL_SEL if teal else NEUTRAL_SEL, rx=4)
        if teal:
            crescent(b, x, y, w, ROW, clip_id)
    if attention:
        b.rect(x + 10, y + 4, 2, ROW - 8, status, rx=1)
    b.circle(x + 24, y + ROW / 2, 3, status)
    b.mid(x + 34, y + ROW / 2, tab, 10, DIM, 400, family="'Cascadia Mono','Consolas',monospace")
    b.mid(x + 46, y + ROW / 2, title, 13, TEXT if selected else T2)
    b.mid(x + w, y + ROW / 2, tag, 10, tag_color, 400, "end")


def sidebar(b, teal, tag):
    b.rect(0, 0, W, 300, PANEL)
    b.mid(20, HEADER / 2, "工作区", 11, FAINT, 600, ls="0.08em")
    b.circle(188, HEADER / 2, 3, WARN)
    b.mid(196, HEADER / 2, "4", 11, WARN, 600)
    b.mid(229, HEADER / 2 - 1, "+", 15, MUTED, 400, "middle")
    b.rect(0, HEADER - 1, W, 1, SEP)

    y = HEADER + 4
    for i, (name, attention, tone, count, selected) in enumerate(WORKSPACES):
        row(b, 8, y, W - 16, name, attention, tone, selected, count, teal, f"{tag}-w{i}")
        y += STEP

    b.rect(0, y + 4, W, SPLIT, PANEL)
    b.rect(0, y + 4, W, 1, SEP)
    b.rect(W / 2 - 14, y + 6, 28, 3, "#2b394a", rx=1.5)
    hy = y + 4 + SPLIT
    b.mid(20, hy + 14, "会话", 11, FAINT, 600, ls="0.08em")
    b.mid(52, hy + 14, "· cob-deck", 11, DIM)
    sy = hy + SESS_HEADER
    for i, (tab, title, tagl, color, status, attention, selected) in enumerate(SESSIONS):
        session_row(b, 8, sy, W - 16, tab, title, tagl, color, status, attention, selected, teal, f"{tag}-s{i}")
        sy += STEP


def zoom(b, x, y, teal, tag):
    """3x crop of the selected row's left 80px."""
    s = 3.0
    b.group(f"translate({x},{y}) scale({s})")
    b.rect(0, 0, 80, ROW, BG)
    b.rect(0, 0, 80, ROW, TEAL_SEL if teal else NEUTRAL_SEL, rx=4)
    if teal:
        crescent(b, 0, 0, 80, ROW, f"{tag}-z")
    b.circle(12, ROW / 2, 3, DANGER)
    b.mid(24, ROW / 2, "cob-deck", 13, TEXT)
    b.end()


def fig():
    width, height = 1380, 820
    b = B(width, height, BG)
    b.text(40, 50, "列表选中态：去掉左侧强调条，改成中性平涂", 20, TEXT, 600)
    b.text(
        40,
        76,
        "那个「月牙」是 kit::row 的 2px 强调色左边框，被 4px 圆角切出来的。去掉它，选中改用中性填充。",
        12,
        MUTED,
    )

    b.text(40, 112, "现在", 12, MUTED, 600)
    b.text(520, 112, "改后", 12, ACCENT, 600)
    s = 1.5
    for i, (x, teal) in enumerate(((40, True), (520, False))):
        b.rect(x - 1, 127, W * s + 2, 300 * s + 2, "none", rx=2, stroke=BORDER, sw=1)
        b.group(f"translate({x},128) scale({s})")
        sidebar(b, teal, f"p{i}")
        b.end()

    # 3x zooms of the selected workspace row
    b.text(40, 600, "选中行左上角 3×", 11, FAINT, 600, ls="0.04em")
    zoom(b, 40, 618, True, "a")
    zoom(b, 320, 618, False, "b")
    b.text(40, 618 + 78 + 16, "2px 边框被圆角切出月牙", 10.5, MUTED)
    b.text(320, 618 + 78 + 16, "平涂 + 圆角，没有左标记", 10.5, MUTED)

    notes_x = 940
    notes = [
        ("选中 = theme.hover_strong", [
            "`mix(panel, text, 0.105)` ≈ #272e39；比 hover（0.055）亮一档，平涂无边框。",
            "颜色不再借用强调色：强调色留给状态点、焦点和主按钮。",
        ]),
        ("不动的部分", [
            "行高 26、圆角 4、左右内缩 4、字重 MEDIUM；状态点、待处理胶囊、",
            "attention 竖条、tab 序号、Agent 标签全部保留。",
        ]),
        ("一次改，全局一致", [
            "kit::row 同时供 FILES / GIT / SEARCH / SSH 选择器 / 侧栏使用，",
            "改一处所有列表一起变；tabs 和图标栏的 active 仍走 theme.selected，不动。",
        ]),
    ]
    ny = 128
    for title, lines in notes:
        b.text(notes_x, ny, title, 12.5, TEXT, 600)
        for i, line in enumerate(lines):
            b.text(notes_x, ny + 18 + i * 16, line, 11, MUTED)
        ny += 30 + len(lines) * 16 + 14

    b.text(
        40,
        height - 34,
        "对比度：选中底色 #272e39 上的正文 #e4e9f0 ≈ 11:1；hover #1d242e 与选中差一档，不会混。",
        11.5,
        T2,
    )
    b.text(width - 40, height - 14, "示意图（非应用截图）", 10.5, FAINT, 400, "end")

    path = os.path.join(HERE, "fig1-selection.svg")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(b.svg())
    print("wrote", path)


if __name__ == "__main__":
    fig()
