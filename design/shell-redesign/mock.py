#!/usr/bin/env python3
"""Generate the SVG mockups for the CobDeck shell-redesign proposal.

These are hand-drawn SVGs that reuse the app's real metrics (titlebar 30, top
bar 34, sidebar 248, dock rail 46, row 26/28) and the default `cobdeck` theme
palette, so a mockup and the implementation can be compared number by number.
They are drawings, not screenshots.

Run:  python mock.py && (render each fig*.svg to png)
"""

import html
import os

HERE = os.path.dirname(os.path.abspath(__file__))

# --- palette: crates/cob-theme/themes/cobdeck.toml + derived chrome colours ---
BG = "#0a0e14"
PANEL = "#111823"
PANEL_ALT = "#172031"
EDITOR = "#0f161f"
TEXT = "#e4e9f0"
T2 = "#c5cdd8"
MUTED = "#8d99aa"
FAINT = "#687280"
DIM = "#565f6b"
DISABLED = "#454d58"
QUIET = "#4a5563"
BORDER = "#263246"
BORDER_SOFT = "#1d252e"
SEP = "#19202a"
HOVER = "#1d242e"
SEL = "#1f3e43"
ACCENT = "#5eead4"
ACCENT_BORDER = "#306c6a"
ACCENT_BG = "#1d3a3f"
DANGER = "#ff7a85"
WARN = "#f2c077"
INFO = "#7cc4ff"
DANGER_BG = "#372833"
WARN_BG = "#333130"

# agent brand colours come from cob-agent's catalog, not the theme
CLAUDE = "#d97757"
CODEX = "#9ae6b4"
GEMINI = "#7cc4ff"

UI = "'Segoe UI','Microsoft YaHei',sans-serif"
MONO = "'Cascadia Mono','Consolas','Microsoft YaHei',monospace"

TITLE_H = 30.0
TOP_BAR_H = 34.0
SIDEBAR_W = 248.0
RAIL_W = 46.0
DOCK_W = 288.0
EDITOR_W = 580.0
ROW_H = 26.0   # kit::ROW_HEIGHT, shared with FILES / GIT / SEARCH


def est_w(s, size):
    w = 0.0
    for ch in s:
        w += size * (1.0 if ord(ch) > 0x2E80 else 0.56)
    return w


class B:
    def __init__(self, w, h, bg=None):
        self.w = w
        self.h = h
        self.p = []
        if bg:
            self.rect(0, 0, w, h, bg)

    def add(self, s):
        self.p.append(s)

    def group(self, transform):
        self.p.append(f'<g transform="{transform}">')

    def end(self):
        self.p.append("</g>")

    def rect(self, x, y, w, h, fill, rx=0, stroke=None, sw=1.0, op=None):
        s = (
            f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}"'
            f' fill="{fill}"'
        )
        if rx:
            s += f' rx="{rx:.2f}"'
        if stroke:
            s += f' stroke="{stroke}" stroke-width="{sw:.2f}"'
        if op is not None:
            s += f' opacity="{op:.3f}"'
        self.p.append(s + "/>")

    def line(self, x1, y1, x2, y2, color, w=1.0, op=None, dash=None):
        s = (
            f'<line x1="{x1:.2f}" y1="{y1:.2f}" x2="{x2:.2f}" y2="{y2:.2f}"'
            f' stroke="{color}" stroke-width="{w:.2f}"'
        )
        if op is not None:
            s += f' opacity="{op:.3f}"'
        if dash:
            s += f' stroke-dasharray="{dash}"'
        self.p.append(s + "/>")

    def circle(self, cx, cy, r, fill=None, stroke=None, sw=1.0, op=None):
        s = f'<circle cx="{cx:.2f}" cy="{cy:.2f}" r="{r:.2f}"'
        s += f' fill="{fill}"' if fill else ' fill="none"'
        if stroke:
            s += f' stroke="{stroke}" stroke-width="{sw:.2f}"'
        if op is not None:
            s += f' opacity="{op:.3f}"'
        self.p.append(s + "/>")

    def text(
        self,
        x,
        y,
        s,
        size=13,
        fill=TEXT,
        weight=400,
        anchor="start",
        family=UI,
        ls=None,
        op=None,
    ):
        a = f' text-anchor="{anchor}"' if anchor != "start" else ""
        w = f' font-weight="{weight}"' if weight != 400 else ""
        l = f' letter-spacing="{ls}"' if ls else ""
        o = f' opacity="{op:.3f}"' if op is not None else ""
        self.p.append(
            f'<text x="{x:.2f}" y="{y:.2f}" font-family="{family}"'
            f' font-size="{size}" fill="{fill}"{a}{w}{l}{o}>'
            f"{html.escape(s)}</text>"
        )

    def mid(self, x, ymid, s, size=13, fill=TEXT, weight=400, anchor="start", **kw):
        self.text(x, ymid + size * 0.36, s, size, fill, weight, anchor, **kw)

    def svg(self):
        return (
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{self.w:.0f}"'
            f' height="{self.h:.0f}" viewBox="0 0 {self.w:.0f} {self.h:.0f}">'
            + "".join(self.p)
            + "</svg>"
        )

    def save(self, name):
        path = os.path.join(HERE, name)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(self.svg())
        print("wrote", path)


# --- shared data ------------------------------------------------------------
WORKSPACES = [
    # name, sessions, attention, worst tone, active
    ("cob-deck", 4, 2, DANGER, True),
    ("cob-site", 3, 1, WARN, False),
    ("infra-notes", 3, 0, ACCENT, False),
    ("sandbox", 1, 1, DANGER, False),
    ("legacy-web", 2, 0, QUIET, False),
]

# tab, title, agent tag, tag colour, status colour, attention, active
SESSIONS = [
    ("1", "侧栏拆分 + 状态聚合", "Claude", CLAUDE, WARN, True, True),
    ("2", "SSH 重连超时排查", "Codex", CODEX, ACCENT, False, False),
    ("2", "补 ui/kit row 测试", "Claude", CLAUDE, QUIET, False, False),
    ("3", "评审 PR #412", "Gemini", GEMINI, DANGER, True, False),
    ("3", "重命名 pane header", "Codex", CODEX, QUIET, False, False),
]


def pill(b, x, y, w, h, fg, bg, label, size=10.5):
    b.rect(x, y, w, h, bg, rx=h / 2, stroke=None)
    b.mid(x + w / 2, y + h / 2, label, size, fg, 600, "middle")


def icon_close(b, x, y, s=10, color=MUTED, w=1.2):
    b.line(x, y, x + s, y + s, color, w)
    b.line(x + s, y, x, y + s, color, w)


def icon_split_col(b, x, y, s=12, color=MUTED, w=1.2):
    b.rect(x, y, s, s, "none", rx=1, stroke=color, sw=w)
    b.line(x + s / 2, y, x + s / 2, y + s, color, w)


def icon_split_row(b, x, y, s=12, color=MUTED, w=1.2):
    b.rect(x, y, s, s, "none", rx=1, stroke=color, sw=w)
    b.line(x, y + s / 2, x + s, y + s / 2, color, w)


def icon_zoom(b, x, y, s=12, color=MUTED, w=1.2):
    b.rect(x + 2, y + 2, s - 4, s - 4, "none", rx=1, stroke=color, sw=w)
    b.line(x, y + 3, x + 2, y + 3, color, w)
    b.line(x + 3, y, x + 3, y + 2, color, w)


def icon_files(b, x, y, s=13, color=MUTED, w=1.2):
    for i in range(3):
        b.line(x, y + 2 + i * 4, x + s, y + 2 + i * 4, color, w)


def icon_search(b, x, y, s=13, color=MUTED, w=1.2):
    b.circle(x + 5, y + 5, 4, stroke=color, sw=w)
    b.line(x + 8, y + 8, x + s - 1, y + s - 1, color, w)


def icon_git(b, x, y, s=13, color=MUTED, w=1.2):
    b.circle(x + 3, y + 2.5, 2, stroke=color, sw=w)
    b.circle(x + 3, y + s - 2.5, 2, stroke=color, sw=w)
    b.circle(x + s - 2.5, y + 4.5, 2, stroke=color, sw=w)
    b.line(x + 3, y + 4.5, x + 3, y + s - 4.5, color, w)
    b.line(x + 5, y + 4.5, x + s - 4.5, y + 4.5, color, w)


# --- titlebar ---------------------------------------------------------------
def titlebar(b, width, host=None):
    """Titlebar at (0,0)-(width,30).

    No app buttons live here: Settings and SSH moved to the bottom of the right
    icon rail. A remote window shows its host as plain text after the brand,
    inside the drag region (non-interactive, so drag / double-click still work).
    """
    b.rect(0, 0, width, TITLE_H, PANEL)
    b.rect(16, 7, 16, 16, ACCENT, rx=4)
    b.mid(24, 15, "C", 11, BG, 700, "middle")
    b.mid(38, 16, "CobDeck", 13, TEXT, 600)
    if host:
        b.mid(38 + est_w("CobDeck", 13) + 9, 16, "· " + host, 12, MUTED)

    for i, glyph in enumerate(("\u2190", "\u2192")):
        cx = width / 2 - 11 + i * 26
        b.rect(cx - 11, 4, 22, 22, PANEL, rx=3)
        b.mid(cx, 15, glyph, 13, T2, 400, "middle")

    for i, glyph in enumerate(("\u2014", "\u25a1", "\u00d7")):
        x = width - 44 * (3 - i)
        b.mid(
            x + 22,
            15,
            glyph,
            12 if glyph != "\u00d7" else 14,
            MUTED if glyph != "\u00d7" else T2,
            400,
            "middle",
        )
    b.rect(0, TITLE_H - 1, width, 1, SEP)


# --- sidebar ----------------------------------------------------------------
def sidebar(b, height, annotate=False):
    """Draws the sidebar in local coordinates (0,0)-(248,height)."""
    b.rect(0, 0, SIDEBAR_W, height, PANEL)

    # workspace section header, same 34px as the tab strip
    b.mid(20, TOP_BAR_H / 2, "工作区", 11, FAINT, 600, ls="0.08em")
    att = sum(w[2] for w in WORKSPACES)
    if att:
        b.circle(188, TOP_BAR_H / 2, 3, WARN)
        b.mid(196, TOP_BAR_H / 2, str(att), 11, WARN, 600)
    b.mid(229, TOP_BAR_H / 2 - 1, "+", 15, MUTED, 400, "middle")
    b.rect(0, TOP_BAR_H - 1, SIDEBAR_W, 1, SEP)

    y = TOP_BAR_H + 4
    for name, count, attention, tone, active in WORKSPACES:
        b.rect(8, y, SIDEBAR_W - 16, ROW_H, SEL if active else "none", rx=3)
        b.circle(20, y + ROW_H / 2, 3, tone)
        b.mid(32, y + ROW_H / 2, name, 13, TEXT if active else T2)
        if attention:
            badge_w = 17.0
            fg = tone
            pill(
                b,
                SIDEBAR_W - 18 - badge_w,
                y + (ROW_H - 16) / 2,
                badge_w,
                16,
                BG if tone == DANGER else BG,
                tone,
                str(attention),
                10.5,
            )
        else:
            b.mid(SIDEBAR_W - 18, y + ROW_H / 2, str(count), 11, DIM, 400, "end")
        y += 28

    # splitter: 8px band, 1px seam and a 28x3 grip on the seam
    sy = TOP_BAR_H + 160
    b.rect(0, sy, SIDEBAR_W, 8, PANEL)
    b.rect(0, sy, SIDEBAR_W, 1, SEP)
    b.rect(SIDEBAR_W / 2 - 14, sy + 2, 28, 3, "#2b394a", rx=1.5)

    # sessions header: names the active workspace so the filter is legible
    hy = sy + 8
    b.mid(20, hy + 14, "会话", 11, FAINT, 600, ls="0.08em")
    b.mid(52, hy + 14, "· cob-deck", 11, DIM)
    b.mid(229, hy + 13, "+", 15, MUTED, 400, "middle")

    # session rows
    ry = hy + 28 + 6
    for tab, title, tag, tag_color, status, attention, active in SESSIONS:
        if ry + ROW_H > height:
            break
        b.rect(8, ry, SIDEBAR_W - 16, ROW_H, SEL if active else "none", rx=3)
        if attention:
            b.rect(8, ry + 4, 2, ROW_H - 8, status, rx=1)
        b.circle(20, ry + ROW_H / 2, 3, status)
        b.mid(28, ry + ROW_H / 2, tab, 10, DIM, 400, family=MONO)
        b.mid(40, ry + ROW_H / 2, title, 13, TEXT if active else T2)
        b.mid(SIDEBAR_W - 16, ry + ROW_H / 2, tag, 10, tag_color, 400, "end")
        ry += 28


def draw_marker(b, x, y, n, color=ACCENT):
    b.circle(x, y, 8.5, fill=ACCENT_BG, stroke=color, sw=1)
    b.mid(x, y, str(n), 10, color, 600, "middle")


# --- editor / dock / pane ---------------------------------------------------
def editor(b, x, y, w, h):
    b.rect(x, y, w, h, EDITOR)
    # header
    b.rect(x, y, w, TOP_BAR_H, PANEL)
    b.rect(x + 8, y + 4, 150, TOP_BAR_H - 4, PANEL_ALT, rx=3)
    b.mid(x + 20, y + TOP_BAR_H / 2 + 1, "UI-SHELL-REDESIGN.md", 11, T2)
    icon_close(b, x + 142, y + 13, 9, MUTED)
    b.mid(x + 172, y + TOP_BAR_H / 2 + 1, "markdown · UTF-8 · LF · saved", 10.5, DIM)
    b.mid(x + w - 92, y + TOP_BAR_H / 2 + 1, "Preview", 10.5, MUTED)
    b.mid(x + w - 36, y + TOP_BAR_H / 2 + 1, "×", 12, MUTED)
    b.rect(x, y + TOP_BAR_H - 1, w, 1, SEP)

    lines = [
        ("# CobDeck 主界面：左侧分区 + 去掉底栏", ACCENT),
        ("", TEXT),
        ("> 多个工作区并行时，一眼看到谁在等我。", MUTED),
        ("", TEXT),
        ("## 1. 左侧栏", ACCENT),
        ("", TEXT),
        ("- 工作区（上）：一行一个 workspace", T2),
        ("- 会话（下）：只列当前工作区的会话", T2),
        ("- 中间分割条：拖动 / 双击复位", T2),
        ("", TEXT),
        ("## 2. 状态聚合", ACCENT),
        ("", TEXT),
        ("| 状态 | 色调 | 工作区徽标 |", T2),
        ("|------|------|------------|", DIM),
        ("| 等待输入 | warn | 琥珀数字 |", T2),
        ("| 被阻塞 | danger | 红色数字 |", T2),
        ("| 工作中 | accent | 无数字 |", T2),
        ("", TEXT),
        ("## 3. 底部状态栏", ACCENT),
        ("", TEXT),
        ("整条移除（26px → 0）。", T2),
        ("设置 / SSH 进右侧图标栏底部。", T2),
        ("", TEXT),
        ("## 4. 验收", ACCENT),
        ("", TEXT),
        ("- 点工作区只切工作区，不跳会话", T2),
    ]
    ty = y + TOP_BAR_H + 28
    for i, (text, color) in enumerate(lines):
        b.mid(x + 18, ty + i * 19 + 6, str(i + 1).rjust(2), 11, DISABLED, 400, "end", family=MONO)
        if text:
            b.mid(x + 34, ty + i * 19 + 6, text, 12.5, color, 400, family=MONO)
    # scrollbar
    b.rect(x + w - 7, y + TOP_BAR_H + 6, 4, 120, BORDER, rx=2)


def dock(b, x, y, w, h):
    b.rect(x, y, w, h, PANEL)
    b.mid(x + 12, y + TOP_BAR_H / 2 + 1, r"D:\workspace\cob-deck", 10.5, T2)
    b.mid(x + w - 20, y + TOP_BAR_H / 2, "↻", 12, MUTED, 400, "middle")
    b.rect(x, y + TOP_BAR_H - 1, w, 1, SEP)

    rows = [
        (0, "▸", "apps"),
        (0, "▸", "crates"),
        (0, "▸", "docs"),
        (0, "▾", "design"),
        (1, "", "shell-redesign"),
        (0, "▸", "scripts"),
        (0, "", "Cargo.lock"),
        (0, "", "Cargo.toml"),
        (0, "", "README.md"),
        (0, "", "rust-toolchain.toml"),
    ]
    ry = y + TOP_BAR_H + 8
    for i, (depth, caret, name) in enumerate(rows):
        selected = name == "shell-redesign"
        if selected:
            b.rect(x + 6, ry, w - 12, 24, HOVER, rx=3)
        tx = x + 12 + depth * 12
        if caret:
            b.mid(tx, ry + 12, caret, 9, MUTED)
        b.mid(tx + 14, ry + 12, name, 12.5, TEXT if selected else T2)
        ry += 26


def rail(b, x, y, w, h, host=None, app=("设置", "SSH")):
    """app: which app buttons sit at the bottom (SSH was deleted 2026-11-18)."""
    """Right icon rail: workspace tools on top, app actions pinned to the bottom.

    The rail is always painted (the dock body is optional), which is exactly why
    Settings / SSH live here: `Ctrl+Shift+B` can hide the sidebar and the dock
    body can be closed, but this column never leaves.
    """
    b.rect(x, y, w, h, PANEL)
    b.line(x + 0.5, y, x + 0.5, y + h, BORDER)

    items = [("文件", icon_files, True), ("搜索", icon_search, False), ("Git", icon_git, False)]
    by = y + 8
    for label, icon, active in items:
        if active:
            b.rect(x + 4, by, w - 8, 42, ACCENT_BG, rx=3)
        icon(b, x + w / 2 - 6, by + 7, 13, ACCENT if active else MUTED)
        b.mid(x + w / 2, by + 33, label, 10, TEXT if active else MUTED, 400, "middle")
        by += 46

    # app actions: separator + one or two buttons, 8px above the bottom
    glyphs = {"设置": "⚙", "SSH": "⇄"}
    rows = [(label, glyphs[label]) for label in app]
    ay = y + h - 8 - 46 * len(rows)
    b.rect(x + w / 2 - 10, ay - 12, 20, 1, SEP)
    for i, (label, glyph) in enumerate(rows):
        yy = ay + i * 46
        b.mid(x + w / 2, yy + 18, glyph, 13, MUTED, 400, "middle")
        b.mid(x + w / 2, yy + 34, label, 10, MUTED, 400, "middle")
    if host and "SSH" in app:
        b.circle(x + w / 2 + 9, ay + 46 * app.index("SSH") + 11, 2.2, ACCENT)


# --- fig 1: the whole window ------------------------------------------------
def fig1():
    W, H = 1720, 1000
    b = B(W, H, BG)

    titlebar(b, W)

    b.group(f"translate(0,{TITLE_H})")
    sidebar(b, H - TITLE_H)
    b.rect(SIDEBAR_W, 0, 1, H - TITLE_H, BORDER)
    b.end()

    # content column: tab strip + pane well
    content_w = W - 249 - EDITOR_W - 1 - DOCK_W - 1 - RAIL_W
    b.rect(249, TITLE_H, content_w, TOP_BAR_H, PANEL)
    b.rect(257, TITLE_H + 4, 74, TOP_BAR_H - 4, PANEL_ALT, rx=3)
    b.circle(267, TITLE_H + 19, 3, ACCENT)
    b.mid(279, TITLE_H + 19, "1", 12, TEXT, 400, family=MONO)
    icon_close(b, 307, TITLE_H + 14, 9, MUTED)
    b.mid(345, TITLE_H + 18, "+", 15, MUTED, 400, "middle")
    b.rect(249, TITLE_H + TOP_BAR_H - 1, content_w, 1, SEP)

    b.rect(249, TITLE_H + TOP_BAR_H, content_w, H - TITLE_H - TOP_BAR_H, BG)
    px, py = 257.0, TITLE_H + TOP_BAR_H + 8
    pw, ph = content_w - 16, H - TITLE_H - TOP_BAR_H - 16
    b.rect(px, py, pw, ph, BG, rx=3, stroke=BORDER_SOFT)
    b.rect(px + 1, py + 1, pw - 2, 27, "#141c28")
    b.mid(px + 12, py + 14, "Claude Code", 11.5, T2)
    hx = px + pw - 74
    icon_zoom(b, hx, py + 8, 12, MUTED)
    icon_split_col(b, hx + 24, py + 8, 12, MUTED)
    icon_split_row(b, hx + 48, py + 8, 12, MUTED)
    icon_close(b, hx + 70, py + 9, 10, MUTED)
    b.rect(px + 1, py + 28, pw - 2, 1, BORDER_SOFT)

    tx = px + 14
    ty = py + 56
    b.circle(tx + 3, ty - 4, 3, ACCENT)
    b.mid(tx + 12, ty - 4, "侧栏拆分 + 状态聚合", 12.5, TEXT, 400, family=MONO)
    b.mid(tx, ty + 24, "Claude Code 想创建新文件：", 12.5, T2, 400, family=MONO)
    b.mid(tx + 16, ty + 43, "docs/UI-SHELL-REDESIGN.md", 12.5, INFO, 400, family=MONO)
    b.mid(tx, ty + 70, "Do you want to create this file?", 12.5, TEXT, 400, family=MONO)
    b.mid(tx, ty + 89, "❯ 1. Yes", 12.5, TEXT, 400, family=MONO)
    b.mid(tx + 14, ty + 108, "2. Yes, and don't ask again in docs/", 12.5, MUTED, 400, family=MONO)
    b.mid(tx + 14, ty + 127, "3. No, and tell Claude what to do differently", 12.5, MUTED, 400, family=MONO)
    b.mid(tx, ty + 155, "Esc to cancel · Tab to amend", 12.5, DIM, 400, family=MONO)
    b.circle(tx + 3, ty + 190, 3, WARN)
    b.mid(tx + 12, ty + 190, "等待你的确认 · 12s", 12.5, WARN, 400, family=MONO)

    editor(b, 805, TITLE_H, EDITOR_W, H - TITLE_H)
    b.rect(1385, TITLE_H, 1, H - TITLE_H, BORDER)
    dock(b, 1386, TITLE_H, DOCK_W, H - TITLE_H)
    rail(b, 1674, TITLE_H, RAIL_W, H - TITLE_H, app=("设置",))

    b.save("fig1-main.svg")


# --- fig 2: the sidebar, annotated ------------------------------------------
def fig2():
    W, H = 1200, 880
    b = B(W, H, BG)
    b.text(40, 44, "左侧栏：上「工作区」、下「会话」", 18, TEXT, 600)
    b.text(
        40,
        68,
        "两区共用 248px 宽；中间 8px 热区可拖动。编号对应下面的说明。",
        11.5,
        MUTED,
    )

    sx, sy, s = 40.0, 96.0, 1.7
    b.rect(sx - 1, sy - 1, SIDEBAR_W * s + 2, 384 * s + 2, "none", rx=2, stroke=BORDER, sw=1)
    b.group(f"translate({sx},{sy}) scale({s})")
    sidebar(b, 384)
    b.end()

    b.text(
        sx,
        sy + 384 * s + 16,
        "（会话区向下继续，侧栏高度跟随窗口；底部不再有状态栏）",
        10.5,
        DIM,
    )

    mx = sx + SIDEBAR_W * s + 26
    nx = 560.0
    notes = [
        # marker local-y, annotation top, title, line1, line2
        (
            17,
            120,
            "工作区头（34px，和标签栏同高）",
            "右边「● 4」是跨工作区的待处理总数：工作区列表滚动后它仍然可见；",
            "点一下跳到下一个待处理会话。",
        ),
        (
            52,
            212,
            "工作区行（28px）",
            "状态点 = 该工作区最严重的会话状态；有待处理会话时右侧换成数字胶囊",
            "（琥珀 = 等待输入，红 = 被阻塞 / 出错）。形状和颜色同时变化，不只靠颜色。",
        ),
        (
            198,
            420,
            "分割条（8px 热区 / 1px 视觉缝）",
            "拖动改上下比例，双击复位 40 / 60，松手写 settings.json；",
            "只改侧栏内部高度，不触发终端 resize。",
        ),
        (
            216,
            488,
            "会话区头（28px）",
            "只列当前工作区的会话，并写出工作区名（这里 cob-deck），避免和上面混淆；",
            "+ 新建会话。",
        ),
        (
            250,
            556,
            "会话行（28px）",
            "待处理行左侧加 2px 竖条；数字是 tab 序号（分屏时定位）；标题是 Agent 发布的",
            "主题，右侧是 Agent 品牌色标签。空闲行只有状态点。",
        ),
    ]
    for i, (ly, ny, title, l1, l2) in enumerate(notes, start=1):
        my = sy + ly * s
        b.line(mx + 10, my, nx - 12, ny - 4, "#2b394a", 1)
        draw_marker(b, mx, my, i)
        b.text(nx, ny, title, 12.5, TEXT, 600)
        b.text(nx, ny + 18, l1, 11.5, MUTED)
        b.text(nx, ny + 34, l2, 11.5, MUTED)

    # why two regions (fills the gap next to the workspace region)
    b.rect(560, 282, 600, 110, HOVER, rx=4, stroke=BORDER, sw=1)
    b.text(578, 304, "为什么拆成两区", 12, TEXT, 600)
    b.text(578, 328, "现状：每个工作区展开后各带一列会话，5 个工作区就是 5 段列表。", 11.5, MUTED)
    b.text(578, 348, "拆开后：工作区固定几行用来扫状态，会话区一次只放一个工作区。", 11.5, MUTED)
    b.text(578, 368, "高度可调：Agent 多时拉高下区，工作区多时拉高上区。", 11.5, MUTED)

    # status legend
    ly = 800
    b.text(40, ly, "状态色（沿用现有 SessionStatus → Tone 映射，不新增颜色）", 11, FAINT, 600, ls="0.04em")
    legend = [
        ("工作中", ACCENT),
        ("思考中", INFO),
        ("等待输入", WARN),
        ("被阻塞", DANGER),
        ("空闲", QUIET),
        ("已退出", DISABLED),
        ("出错", DANGER),
    ]
    lx = 40.0
    for label, color in legend:
        b.circle(lx + 4, ly + 24, 3.5, color)
        b.text(lx + 15, ly + 28, label, 11.5, T2)
        lx += 132

    b.text(W - 40, H - 16, "示意图（非应用截图）", 10.5, FAINT, 400, "end")
    b.save("fig2-sidebar.svg")




# --- fig 3: Settings + SSH live at the bottom of the icon rail --------------
def fig3():
    W, H = 1200, 700
    b = B(W, H, BG)
    b.text(40, 44, "设置 + SSH：放进右侧图标栏底部", 18, TEXT, 600)
    b.text(
        40,
        68,
        "图标栏是唯一常驻的竖向 chrome：侧栏收起（Ctrl+Shift+B）、dock 面板块藏起来，它都还在。",
        11.5,
        MUTED,
    )

    s = 1.3
    px, py = 40.0, 100.0
    crop_h = 300.0
    total_w = DOCK_W + RAIL_W
    b.rect(px - 1, py - 1, total_w * s + 2, crop_h * s + 2, "none", rx=2, stroke=BORDER, sw=1)
    b.group(f"translate({px},{py}) scale({s})")
    dock(b, 0, 0, DOCK_W, crop_h)
    rail(b, DOCK_W, 0, RAIL_W, crop_h, host="ubuntu@10.0.0.24")
    b.end()

    mx = px + total_w * s + 26
    draw_marker(b, mx, py + 29 * s, 1)
    draw_marker(b, mx, py + 221 * s, 2)

    nx = 540.0
    b.text(nx, 130, "工作区工具（FILES / SEARCH / GIT）", 13, TEXT, 600)
    b.text(nx, 149, "这一组是「当前工作区的工具」，保持不动。", 11.5, MUTED)
    b.text(nx, 165, "图标栏没有折叠态：dock 面板块关掉，它仍然在。", 11.5, MUTED)

    b.text(nx, 380, "应用动作：⚙ 设置 + ⇄ SSH", 13, TEXT, 600)
    b.text(nx, 399, "1px 分隔线（20px 宽）把它们和上面隔开，读作两组。", 11.5, MUTED)
    b.text(nx, 415, "SSH 在远程窗口时图标右上角有 4px accent 点；悬浮显示 host。", 11.5, MUTED)
    b.text(nx, 431, "最矮 480px 的窗口也放得下：5 × 46 + 分隔线 ≈ 250px。", 11.5, MUTED)

    b.text(nx, 520, "host 不再跟着按钮走，搬到标题栏品牌后面", 13, TEXT, 600)
    b.rect(548, 536, 430, 30, PANEL_ALT, rx=4, stroke=BORDER)
    b.rect(564, 543, 16, 16, ACCENT, rx=4)
    b.mid(572, 551, "C", 11, BG, 700, "middle")
    b.mid(586, 552, "CobDeck", 13, TEXT, 600)
    b.mid(586 + est_w("CobDeck", 13) + 9, 552, "· ubuntu@10.0.0.24", 12, MUTED)
    b.text(
        548,
        586,
        "应用内标题栏：品牌后面跟 host（非交互，拖动 / 双击最大化照旧）。",
        11.5,
        MUTED,
    )
    b.text(
        548,
        602,
        "OS 窗口标题同样带上：Window::set_window_title。",
        11.5,
        MUTED,
    )

    b.text(
        40,
        H - 34,
        "没选「标题栏 chip」：和设置分居两角，而且标题栏多一个可点元素（原因见 README §8.2）。",
        11.5,
        DIM,
    )
    b.text(W - 40, H - 16, "示意图（非应用截图）", 10.5, FAINT, 400, "end")
    b.save("fig3-placement.svg")


# --- fig 4: the height ledger ------------------------------------------------
def bracket(b, x, y1, y2, color, label, label_x, label_y):
    b.line(x, y1, x, y2, color, 1)
    b.line(x - 4, y1, x + 4, y1, color, 1)
    b.line(x - 4, y2, x + 4, y2, color, 1)
    b.text(label_x, label_y, label, 11.5, color, 600)


def fig4():
    W, H = 1600, 740
    b = B(W, H, BG)
    b.text(48, 52, "底栏移除：高度账", 20, TEXT, 600)
    b.text(
        48,
        82,
        "底栏高 26px（上边线画在里面）；整条去掉后内容区一直画到窗口底边。",
        12,
        MUTED,
    )

    def window(x, y, w, h, with_status, app_actions):
        rail_w = 34.0
        body = w - rail_w
        b.rect(x, y, w, h, BG, rx=4, stroke=BORDER)
        b.rect(x, y, w, 26, PANEL_ALT, rx=4)
        b.rect(x, y + 18, w, 8, PANEL_ALT)
        b.line(x, y + 26, x + w, y + 26, SEP)
        b.rect(x + 9, y + 9, 8, 8, ACCENT, rx=2)
        b.text(x + 21, y + 17, "CobDeck", 8.5, MUTED)
        for i in range(3):
            b.rect(x + w - 40 + i * 13, y + 9.5, 7, 7, DIM, rx=1)
        # icon rail (always painted)
        b.rect(x + body, y + 26, rail_w, h - 26, PANEL)
        b.line(x + body, y + 26, x + body, y + h, BORDER)
        for i in range(3):
            b.rect(
                x + body + 12,
                y + 36 + i * 18,
                10,
                10,
                ACCENT_BG if i == 0 else "#243043",
                rx=2,
            )
        if app_actions:
            b.rect(x + body + 6, y + h - 86, 22, 1, SEP)
            for i in range(2):
                b.rect(x + body + 12, y + h - 78 + i * 26, 10, 10, "#2b394a", rx=2)
            b.rect(x + body + 5, y + h - 84, 24, 64, "none", rx=4, stroke=ACCENT, sw=1.4)
        b.rect(x, y + 26, body, 28, PANEL)
        b.rect(x + 8, y + 32, 56, 16, PANEL_ALT, rx=2)
        b.line(x, y + 54, x + body, y + 54, SEP)
        content_h = h - 54 - (26 if with_status else 0)
        b.rect(x, y + 54, body, content_h, BG)
        for i in range(10):
            b.rect(
                x + 18,
                y + 74 + i * 16,
                (body - 120) * (0.4 + 0.5 * ((i * 3) % 5) / 5),
                4,
                "#1b2432",
                rx=2,
            )
        if with_status:
            b.rect(x, y + h - 26, body, 26, DANGER_BG)
            b.rect(x, y + h - 26, body, 1, DANGER)
            b.mid(
                x + 18,
                y + h - 13,
                "状态栏 26px（整条移除）：⚙ 设置 · ⇄ SSH · 37×31 · UTF-8 · LF · fps · v0.1.0",
                9.5,
                DANGER,
                500,
            )
        return content_h

    ay, aw, ah = 142.0, 600.0, 460.0
    b.text(60, 128, "现在", 12, MUTED, 600)
    ch_a = window(60, ay, aw, ah, True, False)
    b.text(820, 128, "改后（推荐）", 12, ACCENT, 600)
    ch_b = window(820, ay, aw, ah, False, True)

    bracket(b, 690, ay + 54, ay + 54 + ch_a, MUTED, f"内容区 {ch_a:.0f}px", 700, ay + 54 + ch_a / 2 + 4)
    bracket(
        b,
        1450,
        ay + 54,
        ay + 54 + ch_b,
        ACCENT,
        f"内容区 {ch_b:.0f}px",
        1460,
        ay + 54 + ch_b / 2 + 4,
    )
    b.text(1460, ay + 54 + ch_b / 2 + 20, "+26px", 11, ACCENT, 600)

    b.text(
        48,
        660,
        "1600×900 窗口：内容区 810 → 836 px（+3.2%）；终端大约多 1 行。",
        12,
        T2,
    )
    b.text(
        48,
        684,
        "底栏每一项都有去处：⚙ / ⇄ 进右侧图标栏，编码进编辑器头部，版本进设置→关于；37×31 与 fps 直接删除。",
        12,
        MUTED,
    )
    b.save("fig4-before-after.svg")


if __name__ == "__main__":
    fig1()
    fig2()
    fig3()
    fig4()
