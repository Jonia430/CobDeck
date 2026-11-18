#!/usr/bin/env python3
"""Sidebar mockup for the multi-host proposal: flat workspace list vs grouped
by host. Reuses the palette and small helpers from ../shell-redesign/mock.py.

    now:   [ 工作区 ]  cob-deck / cob-site / infra-notes / sandbox / legacy-web
    after: [ 工作区 ]  ▾ 10.0.0.24   cob-deck / cob-site
                       ▾ 10.0.0.31   infra-notes / sandbox
                       ▸ box-prod    1 个工作区
    (会话区、标签栏、pane、编辑器、dock、图标栏一个像素都不动)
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
    SESSIONS,
    T2,
    TEXT,
    WARN,
    draw_marker,
    est_w,
    pill,
)

SIDEBAR_W = 248.0
TOP_BAR_H = 34.0
ROW_H = 26.0
STEP = 28.0
HEIGHT = 486.0
SPLIT_Y = 286.0

FLAT = [
    ("cob-deck", 4, 2, DANGER, True),
    ("cob-site", 3, 1, WARN, False),
    ("infra-notes", 3, 0, ACCENT, False),
    ("sandbox", 1, 1, DANGER, False),
    ("legacy-web", 2, 0, QUIET, False),
]

HOSTS = [
    # ip, state (open / collapsed / offline), workspaces[(name, attention, tone, count, active)], count
    (
        "10.0.0.24",
        "open",
        [("cob-deck", 2, DANGER, 4, True), ("cob-site", 1, WARN, 3, False)],
        0,
    ),
    (
        "10.0.0.31",
        "open",
        [("infra-notes", 0, ACCENT, 3, False), ("sandbox", 1, DANGER, 1, False)],
        0,
    ),
    ("10.0.2.7", "collapsed", [], 1),
    ("10.0.9.9", "offline", [], 2),
]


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


def header(b, attention):
    b.mid(20, TOP_BAR_H / 2, "工作区", 11, FAINT, 600, ls="0.08em")
    if attention:
        b.circle(188, TOP_BAR_H / 2, 3, WARN)
        b.mid(196, TOP_BAR_H / 2, str(attention), 11, WARN, 600)
    b.mid(229, TOP_BAR_H / 2 - 1, "+", 15, MUTED, 400, "middle")
    b.rect(0, TOP_BAR_H - 1, SIDEBAR_W, 1, SEP)


def badge(b, y, attention, tone, count):
    if attention:
        pill(b, SIDEBAR_W - 18 - 17, y + (ROW_H - 16) / 2, 17, 16, BG, tone, str(attention), 10.5)
    else:
        b.mid(SIDEBAR_W - 18, y + ROW_H / 2, str(count), 11, DIM, 400, "end")


def workspace_row(b, y, name, attention, tone, active, count, indent):
    x = 8 + indent
    w = SIDEBAR_W - 16 - indent
    b.rect(x, y, w, ROW_H, "#1f3e43" if active else "none", rx=3)
    b.circle(x + 12, y + ROW_H / 2, 3, tone)
    b.mid(x + 24, y + ROW_H / 2, name, 13, TEXT if active else T2)
    badge(b, y, attention, tone, count)


def session_section(b, split_y, height):
    b.rect(0, split_y, SIDEBAR_W, 8, PANEL)
    b.rect(0, split_y, SIDEBAR_W, 1, SEP)
    b.rect(SIDEBAR_W / 2 - 14, split_y + 2, 28, 3, "#2b394a", rx=1.5)
    hy = split_y + 8
    b.mid(20, hy + 14, "会话", 11, FAINT, 600, ls="0.08em")
    b.mid(52, hy + 14, "· cob-deck", 11, DIM)
    ry = hy + 28 + 6
    for tab, title, tag, tag_color, status, attention, active in SESSIONS:
        if ry + ROW_H > height:
            break
        b.rect(8, ry, SIDEBAR_W - 16, ROW_H, "#1f3e43" if active else "none", rx=3)
        if attention:
            b.rect(8, ry + 4, 2, ROW_H - 8, status, rx=1)
        b.circle(20, ry + ROW_H / 2, 3, status)
        b.mid(28, ry + ROW_H / 2, tab, 10, DIM, 400, family="'Cascadia Mono','Consolas',monospace")
        b.mid(40, ry + ROW_H / 2, title, 13, TEXT if active else T2)
        b.mid(SIDEBAR_W - 16, ry + ROW_H / 2, tag, 10, tag_color, 400, "end")
        ry += STEP


def flat_sidebar(b, height):
    b.rect(0, 0, SIDEBAR_W, height, PANEL)
    header(b, 4)
    y = TOP_BAR_H + 4
    for name, count, attention, tone, active in FLAT:
        workspace_row(b, y, name, attention, tone, active, count, 0)
        y += STEP
    b.mid(20, y + 22, "（只有 1 台主机：不画主机行，和平铺完全一样）", 9.5, DIM)
    session_section(b, SPLIT_Y, height)


def grouped_sidebar(b, height, mark=False):
    b.rect(0, 0, SIDEBAR_W, height, PANEL)
    header(b, 4)
    y = TOP_BAR_H + 4
    marks = {}
    for ip, state, workspaces, count in HOSTS:
        # host row
        ip_color = MUTED if state == "offline" else (TEXT if any(w[4] for w in workspaces) else T2)
        if state != "offline":
            caret(b, 15, y + ROW_H / 2, state == "open")
        b.mid(26, y + ROW_H / 2, ip, 11.5, ip_color, 600, family="'Cascadia Mono','Consolas',monospace")
        if state == "offline":
            b.mid(SIDEBAR_W - 18, y + ROW_H / 2, f"未连接 · {count} 个工作区", 10, DIM, 400, "end")
        elif state == "collapsed":
            b.mid(SIDEBAR_W - 18, y + ROW_H / 2, f"{count} 个工作区", 10, DIM, 400, "end")
        else:
            attention = sum(w[1] for w in workspaces)
            tone = DANGER if any(w[2] == DANGER for w in workspaces if w[1]) else WARN
            if attention:
                pill(b, SIDEBAR_W - 18 - 17, y + (ROW_H - 16) / 2, 17, 16, BG, tone, str(attention), 10.5)
        marks.setdefault("host", y + ROW_H / 2)
        y += STEP
        # tree guide line down the children column
        if workspaces:
            top = y - 2
            bottom = y + STEP * (len(workspaces) - 1) + ROW_H - 2
            b.rect(20.5, top, 1, bottom - top, BORDER)
            for i, (name, attention, tone, count, active) in enumerate(workspaces):
                workspace_row(b, y, name, attention, tone, active, count, 16)
                if i == 0:
                    marks.setdefault("ws", y + ROW_H / 2)
                y += STEP
        y += 6
    session_section(b, SPLIT_Y, height)
    if mark:
        marks["sessions"] = SPLIT_Y + 8 + 14
        marks["header"] = TOP_BAR_H / 2
    return marks


def fig():
    W, H = 1300, 920
    b = B(W, H, BG)
    b.text(40, 50, "只改左上角：工作区按主机分组", 20, TEXT, 600)
    b.text(
        40,
        76,
        "左：现在（单主机，工作区平铺）。右：多主机（IP 一行，工作区缩进挂在下面）。其它区域一个像素都不动。",
        12,
        MUTED,
    )

    s = 1.5
    oy = 128.0
    b.text(40, oy - 16, "现在", 12, MUTED, 600)
    b.text(460, oy - 16, "多主机", 12, ACCENT, 600)

    b.rect(39, oy - 1, SIDEBAR_W * s + 2, HEIGHT * s + 2, "none", rx=2, stroke=BORDER, sw=1)
    b.group(f"translate(40,{oy}) scale({s})")
    flat_sidebar(b, HEIGHT)
    b.end()

    marks = None
    b.rect(459, oy - 1, SIDEBAR_W * s + 2, HEIGHT * s + 2, "none", rx=2, stroke=BORDER, sw=1)
    b.group(f"translate(460,{oy}) scale({s})")
    marks = grouped_sidebar(b, HEIGHT, mark=True)
    b.end()

    mx = 460 + SIDEBAR_W * s + 26
    nx = 920.0
    notes = [
        ("header", "头部汇总", [
            "`●N` 仍是跨主机、跨工作区的待处理总数；`+` 打开菜单（新建工作区 / SSH 连接）。",
        ]),
        ("host", "主机行（26px，仅当 >1 台主机时出现）", [
            "`▾ 10.0.0.24`：等宽 IP，右侧是该主机的待处理合计。",
            "`▸ 10.0.2.7`：折叠，只看数量；`10.0.9.9`：未连接，点它才连。",
            "右键：新建工作区 / 断开连接 / 关闭全部 / 新窗口。",
        ]),
        ("ws", "工作区行（26px，缩进 16px + 1px 树线）", [
            "行内只有状态点、名字、待处理胶囊；右侧不再有 ×。",
            "右键 → 关闭工作区（二次确认）；缩进和树线沿用老的挂法。",
        ]),
        ("sessions", "会话区完全不变", [
            "仍然只显示当前工作区的会话，头和行都不动。",
        ]),
    ]
    for i, (key, title, lines) in enumerate(notes, start=1):
        draw_marker(b, mx, oy + marks[key] * s, i)

    # text blocks: the first three follow the workspace area, the last sits next
    # to the session header so each number is near its marker
    ys = [150, 205, 320, oy + marks["sessions"] * s - 10]
    for i, (key, title, lines) in enumerate(notes, start=1):
        ny = ys[i - 1]
        b.text(nx, ny, f"{i}", 11, ACCENT, 700)
        b.text(nx + 16, ny, title, 12.5, TEXT, 600)
        for j, line in enumerate(lines):
            b.text(nx + 16, ny + 18 + j * 16, line, 10.5, MUTED)

    b.text(
        40,
        H - 34,
        "标签栏 / pane / 编辑器 / dock / 图标栏：一个像素都不动。分组只在 248px 宽的「工作区」区里发生。",
        11.5,
        T2,
    )
    b.text(W - 40, H - 14, "示意图（非应用截图）", 10.5, FAINT, 400, "end")
    path = os.path.join(HERE, "fig1-workspace-groups.svg")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(b.svg())
    print("wrote", path)


if __name__ == "__main__":
    fig()
