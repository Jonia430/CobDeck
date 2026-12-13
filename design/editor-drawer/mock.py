#!/usr/bin/env python3
"""Generate the SVG mockups for the CobDeck editor-drawer proposal.

These are hand-drawn SVGs that reuse the app's real metrics (titlebar 30, top
bar 34, sidebar 248, dock 288, rail 46, row 26/28) and the default `cobdeck`
theme palette, so a mockup and the implementation can be compared number by
number. They are drawings, not screenshots.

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
CODE_BG = "#0c121a"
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
GREEN = "#7ee2a8"
GREEN_BG = "#17342a"
RED_BG = "#3a2228"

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
SEAM = 1.0
WIN_W = 1720.0
WIN_H = 1000.0
DRAWER_W = 430.0          # 25% of 1720
DRAWER_X = WIN_W - RAIL_W - DRAWER_W   # 1244
RAIL_X = WIN_W - RAIL_W    # 1674
DOCK_X = RAIL_X - DOCK_W   # 1386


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

    def raw(self, s):
        self.p.append(s)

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

    def path(self, d, fill, stroke=None, sw=1.0, op=None):
        s = f'<path d="{d}" fill="{fill}"'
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


def pill(b, x, y, w, h, fg, bg, label, size=10.5, weight=600):
    b.rect(x, y, w, h, bg, rx=h / 2)
    b.mid(x + w / 2, y + h / 2, label, size, fg, weight, "middle")


def close_x(b, x, y, s=8, color=MUTED, w=1.2):
    b.line(x, y, x + s, y + s, color, w)
    b.line(x + s, y, x, y + s, color, w)


def marker(b, x, y, n, color=ACCENT):
    b.circle(x, y, 9, BG, color, 1.2)
    b.mid(x, y, str(n), 9.5, color, 700, "middle", family=UI)


# --------------------------------------------------------------------------
# fig 1: full window, drawer open, annotated
# --------------------------------------------------------------------------

def draw_sidebar(b, ox, oy):
    x = ox
    y = oy + TITLE_H
    b.rect(x, y, SIDEBAR_W, WIN_H - TITLE_H, PANEL)
    b.text(x + 12, y + 22, "工作区", 11, MUTED, 600)
    pill(b, x + 196, y + 11, 22, 15, WARN, WARN_BG, "4", 9)
    b.text(x + 226, y + 22, "+", 15, MUTED, 400, "middle")

    rows = [
        ("cob-deck", "②", WARN, True),
        ("cob-site", "①", WARN, False),
        ("infra-notes", "3", ACCENT, False),
        ("sandbox", "①", DANGER, False),
        ("legacy-web", "2", QUIET, False),
    ]
    ry = y + TOP_BAR_H
    for i, (name, badge, tone, active) in enumerate(rows):
        top = ry + i * 28
        if active:
            b.rect(x + 6, top + 1, SIDEBAR_W - 12, 26, SEL, rx=4)
        b.circle(x + 16, top + 14, 3.2, tone)
        b.text(x + 28, top + 18, name, 12, TEXT if active else T2, 500)
        pill(b, x + 198, top + 7, 20 if len(badge) == 1 else 24, 14, tone, BG, badge, 8.5)

    div_y = ry + 5 * 28 + 6
    b.line(x + 10, div_y, x + SIDEBAR_W - 10, div_y, SEP)
    b.mid(x + 12, div_y + 12, "会话 · cob-deck", 10, MUTED, 600)
    b.text(x + 226, div_y + 14, "+", 13, MUTED, 400, "middle")

    sessions = [
        ("侧栏拆分 + 状态聚合", "Claude", CLAUDE, ACCENT, DANGER, True),
        ("SSH 重连超时排查", "Codex", CODEX, ACCENT, None, False),
        ("补 ui/kit row 测试", "Claude", CLAUDE, QUIET, None, False),
        ("评审 PR #412", "Gemini", GEMINI, DANGER, DANGER, False),
        ("重命名 pane header", "Codex", CODEX, QUIET, None, False),
    ]
    sy = div_y + 24
    for i, (title, agent, color, status, dot, active) in enumerate(sessions):
        top = sy + i * 28
        if active:
            b.rect(x + 6, top + 1, SIDEBAR_W - 12, 26, HOVER, rx=4)
            b.rect(x + 6, top + 5, 2, 18, ACCENT, rx=1)
        b.circle(x + 17, top + 14, 2.6, dot or QUIET)
        b.text(x + 26, top + 18, title, 11.5, TEXT if active else T2, 500)
        tag_w = est_w(agent, 9.5) + 10
        b.rect(x + SIDEBAR_W - 12 - tag_w, top + 8, tag_w, 13, BG, rx=6)
        b.text(
            x + SIDEBAR_W - 12 - tag_w / 2,
            top + 17.5,
            agent,
            9,
            color,
            500,
            "middle",
        )


def draw_tab_bar(b, ox, oy):
    x = ox + SIDEBAR_W + SEAM
    y = oy + TITLE_H
    w = 1720 - SIDEBAR_W - SEAM - RAIL_W
    b.rect(x, y, w, TOP_BAR_H, BG)
    b.line(x, y + TOP_BAR_H, x + w, y + TOP_BAR_H, SEP)
    tabs = [("1", True), ("2", False)]
    tx = x + 6
    for i, (label, active) in enumerate(tabs):
        tw = 56
        if active:
            b.rect(tx, y + 5, tw, TOP_BAR_H - 5, PANEL_ALT, rx=4)
            b.line(tx + 8, y + TOP_BAR_H - 1, tx + tw - 8, y + TOP_BAR_H - 1, ACCENT, 2)
        b.text(tx + 12, y + 21, label, 11, TEXT if active else MUTED, 600)
        close_x(b, tx + tw - 16, y + 13)
        tx += tw + 4
    b.text(tx + 8, y + 21, "+", 14, MUTED, 400, "middle")


def draw_pane(b, ox, oy):
    x = ox + SIDEBAR_W + SEAM
    y = oy + TITLE_H + TOP_BAR_H
    w = 1720 - SIDEBAR_W - SEAM - RAIL_W
    h = WIN_H - TITLE_H - TOP_BAR_H
    b.rect(x, y, w, h, BG)
    # pane well gutters
    px = x + 8
    py = y + 8
    pw = w - 16
    ph = h - 16
    b.rect(px, py, pw, ph, CODE_BG, rx=2)
    # pane header
    b.rect(px, py, pw, 30, PANEL_ALT)
    b.circle(px + 14, py + 15, 3, ACCENT)
    b.text(px + 24, py + 19, "Claude Code", 11.5, TEXT, 600)
    b.text(px + 108, py + 19, "· 等待你的确认", 10, WARN, 400)
    for i, g in enumerate(["◫", "◱", "×"]):
        b.text(px + pw - 66 + i * 20, py + 19, g, 11, MUTED, 400, "middle")

    tx = px + 18
    ty = py + 56
    lh = 20
    b.text(tx, ty, "● Claude Code", 11.5, MUTED, 600)
    ty += 30
    b.text(tx, ty, "侧栏拆分 + 状态聚合 · Claude Code 想创建新文件：", 11.5, T2)
    ty += lh
    b.text(tx + 4, ty, "docs/UI-SHELL-REDESIGN.md", 11.5, INFO)
    ty += lh + 6
    b.text(tx, ty, "Do you want to create this file?", 11.5, T2)
    ty += 8
    b.rect(tx - 8, ty, 336, 22, SEL, rx=3)
    b.text(tx, ty + 15, "❯ 1. Yes", 11.5, ACCENT, 600)
    ty += 24
    b.text(tx, ty + 8, "  2. Yes, and don't ask again in docs/", 11.5, MUTED)
    ty += lh
    b.text(tx, ty + 8, "  3. No, and tell Claude what to do differently", 11.5, MUTED)
    ty += lh + 12
    b.text(tx, ty, "Esc to cancel · Tab to amend", 10.5, FAINT)
    ty += 44
    b.text(tx, ty, "✳ 正在分析 pane 宽度与布局约束…", 11.5, MUTED)
    ty += 24
    b.text(tx, ty, "  ⎿ 已读取 apps/desktop/src/app.rs", 10.5, FAINT)
    ty += 20
    b.text(tx, ty, "  ⎿ 已读取 apps/desktop/src/app/editor/mod.rs", 10.5, FAINT)

    # status pill near the bottom of the pane
    pill(b, tx, py + ph - 54, 150, 22, WARN, WARN_BG, "等待你的确认 · 12s", 10.5)
    # prompt
    b.text(tx, py + ph - 20, "❯", 13, ACCENT, 600, family=MONO)
    b.rect(tx + 18, py + ph - 29, 7, 15, ACCENT, op=0.85)


def draw_dock_under(b, ox, oy):
    """The dock panel is still painted underneath; the drawer covers it."""
    x = ox + DOCK_X
    y = oy + TITLE_H
    b.rect(x, y, DOCK_W, WIN_H - TITLE_H, PANEL)
    b.text(x + 12, y + 20, "FILES", 10.5, MUTED, 600)
    b.text(x + DOCK_W - 14, y + 20, "⌕", 12, MUTED, 400, "middle")
    rows = ["apps", "  src", "  tests", "crates", "  cob-git", "  cob-term-core", "docs", "scripts"]
    for i, r in enumerate(rows):
        b.text(x + 12 + (8 if r.startswith("  ") else 0), y + 44 + i * 22, r, 10.5, T2)


def draw_drawer(b, ox, oy):
    x = ox + DRAWER_X
    y = oy + TITLE_H
    w = DRAWER_W
    h = WIN_H - TITLE_H

    # left shadow (the SVG stand-in for the two-layer GPUI elevation)
    b.raw(
        f'<defs><linearGradient id="drawerShadow" x1="0" y1="0" x2="1" y2="0">'
        f'<stop offset="0" stop-color="#000000" stop-opacity="0"/>'
        f'<stop offset="1" stop-color="#000000" stop-opacity="0.55"/>'
        f"</linearGradient></defs>"
    )
    b.rect(x - 34, y + 8, 34, h - 16, "url(#drawerShadow)")
    b.rect(x - 8, y + 4, 8, h - 8, "#000000", op=0.28)

    # panel: rounded left corners, square right edge against the rail
    d = (
        f"M {x + 12:.2f} {y:.2f} L {x + w:.2f} {y:.2f} L {x + w:.2f} {y + h:.2f} "
        f"L {x + 12:.2f} {y + h:.2f} Q {x:.2f} {y + h:.2f} {x:.2f} {y + h - 12:.2f} "
        f"L {x:.2f} {y + 12:.2f} Q {x:.2f} {y:.2f} {x + 12:.2f} {y:.2f} Z"
    )
    b.path(d, EDITOR, BORDER, 1.0)

    # tab strip
    b.rect(x + 12, y, w - 12, TOP_BAR_H, PANEL)
    b.line(x + 12, y + TOP_BAR_H, x + w, y + TOP_BAR_H, BORDER_SOFT)
    tabs = [("pane.rs", 118, True), ("diff: app.rs", 132, False)]
    tx = x + 12
    for label, tw, active in tabs:
        if active:
            b.rect(tx, y + 4, tw, TOP_BAR_H - 4, EDITOR, rx=3)
            b.line(tx + 10, y + TOP_BAR_H - 1, tx + tw - 10, y + TOP_BAR_H - 1, ACCENT, 2)
        b.text(tx + 10, y + 21, label, 10.5, TEXT if active else MUTED, 500)
        if active:
            b.text(tx + 10 + est_w(label, 10.5) + 6, y + 21, "●", 7, ACCENT, 400)
        close_x(b, tx + tw - 16, y + 13, 7, MUTED)
        tx += tw + 2
    b.text(x + w - 56, y + 21, "▾", 11, MUTED, 400, "middle")
    b.text(x + w - 26, y + 21, "»", 13, MUTED, 400, "middle")
    b.line(x + w - 68, y + 9, x + w - 68, y + 25, BORDER)

    # metadata row
    my = y + TOP_BAR_H
    b.rect(x + 12, my, w - 12, 32, EDITOR)
    b.line(x + 12, my + 32, x + w, my + 32, BORDER_SOFT)
    b.text(x + w - 76, my + 20, "Rust · 12.4 KB · UTF-8 · LF · 未保存", 9.5, MUTED, 400, "end")
    b.rect(x + w - 62, my + 8, 38, 17, ACCENT_BG, rx=3)
    b.mid(x + w - 43, my + 16, "全屏", 9, ACCENT, 500, "middle")
    b.text(x + w - 16, my + 20, "×", 11, MUTED, 400, "middle")

    # code body
    cy = my + 32
    b.rect(x + 12, cy, w - 12, y + h - cy, CODE_BG)
    gutter = 46
    b.line(x + 12 + gutter, cy, x + 12 + gutter, y + h, BORDER_SOFT)

    code = [
        ("use gpui::{div, px, Context, IntoElement};", MUTED),
        ("", None),
        ("pub(super) fn render_editor_drawer(", ACCENT),
        ("    &self,", T2),
        ("    window: &mut Window,", T2),
        ("    cx: &mut Context<Self>,", T2),
        (") -> AnyElement {", T2),
        ("    let width = self.editor_drawer_width(", T2),
        ("        logical_window_size(window).0,", T2),
        ("    );", T2),
        ("    div()", T2),
        ('        .id("editor-drawer")', INFO),
        ("        .absolute()", T2),
        ("        .top(px(TITLEBAR_HEIGHT))", T2),
        ("        .right(px(DOCK_RAIL_WIDTH))", T2),
        ("        .w(px(width))", T2),
        ("        .h_full()", T2),
        ("        .occlude()", T2),
        ("        .rounded_l(px(12.0))", T2),
        ("        .border_l_1()", T2),
        ("        .border_color(rgba(theme.border))", T2),
        ("        .shadow(drawer_shadow(&self.theme))", T2),
        ("        .child(self.render_editor(window, cx))", T2),
        ("        .into_any_element()", T2),
        ("}", T2),
        ("", None),
        ("/// 25% of the viewport, clamped so the", FAINT),
        ("/// bottom layer keeps a usable width.", FAINT),
        ("fn editor_drawer_width(viewport: f32) -> f32 {", ACCENT),
        ("    (viewport * 0.25).clamp(360.0, 560.0)", T2),
        ("}", T2),
        ("", None),
        ("// The drawer never changes the pane width;", FAINT),
        ("// the terminal PTY keeps its column count.", FAINT),
    ]
    marks = {4: GREEN, 12: WARN, 13: GREEN, 19: WARN, 30: GREEN}
    top = cy + 18
    for i, (line, color) in enumerate(code):
        ln = i + 1
        ly = top + i * 20
        if ly > y + h - 16:
            break
        if ln in marks:
            b.rect(x + 15, ly - 10, 3, 16, marks[ln], rx=1.5)
        b.text(x + 12 + gutter - 12, ly + 4, str(ln), 9, QUIET, 400, "end")
        if line:
            b.text(x + 12 + gutter + 10, ly + 4, line, 10.5, color or T2, family=MONO)

    # scrollbar thumb
    b.rect(x + w - 8, cy + 20, 3, 120, BORDER, rx=1.5)


def draw_rail(b, ox, oy):
    x = ox + RAIL_X
    y = oy + TITLE_H
    b.rect(x, y, RAIL_W, WIN_H - TITLE_H, PANEL)
    b.line(x, y, x, y + WIN_H - TITLE_H, BORDER)

    def button(i, glyph, label, active=False, dot=None):
        by = y + 8 + i * 46
        if active:
            b.rect(x + 4, by, 38, 42, ACCENT_BG, rx=6)
        b.text(x + 23, by + 17, glyph, 15, ACCENT if active else MUTED, 400, "middle")
        b.text(
            x + 23,
            by + 33,
            label,
            9,
            ACCENT if active else MUTED,
            500,
            "middle",
        )
        if dot:
            b.circle(x + 37, by + 6, 3, dot)

    button(0, "✎", "编辑", True, DANGER)
    button(1, "▤", "文件", False)
    button(2, "⌕", "搜索", False)
    button(3, "⑂", "Git", False)
    b.line(x + 13, y + WIN_H - TITLE_H - 52, x + 33, y + WIN_H - TITLE_H - 52, SEP)
    b.text(x + 23, y + WIN_H - TITLE_H - 26, "⚙", 15, MUTED, 400, "middle")
    b.text(x + 23, y + WIN_H - TITLE_H - 10, "设置", 9, MUTED, 400, "middle")


def draw_titlebar(b, ox, oy):
    b.rect(ox, oy, WIN_W, TITLE_H, PANEL)
    b.line(ox, oy + TITLE_H, ox + WIN_W, oy + TITLE_H, BORDER_SOFT)
    b.rect(ox + 12, oy + 8, 14, 14, ACCENT, rx=4)
    b.text(ox + 32, oy + 20, "CobDeck", 11.5, TEXT, 600)
    b.text(ox + 96, oy + 20, "· cob-deck", 10.5, MUTED, 400)
    b.text(ox + 862, oy + 20, "←", 13, MUTED, 400, "middle")
    b.text(ox + 898, oy + 20, "→", 13, DISABLED, 400, "middle")
    for i, g in enumerate(["—", "□", "×"]):
        b.text(ox + 1636 + i * 28, oy + 20, g, 12, MUTED, 400, "middle")


def fig1():
    W = 2080
    H = 1180
    b = B(W, H, "#070a0f")
    b.text(40, 34, "CobDeck · 编辑器 / Git diff 右侧抽屉（方案示意）", 19, TEXT, 700)
    b.text(
        40,
        58,
        "1720×1000 设计窗口 · 默认 cobdeck 主题 · 分层：L1 底座 / L2 抽屉 / L3 rail",
        11.5,
        MUTED,
    )

    ox, oy = 40, 96
    b.rect(ox, oy, WIN_W, WIN_H, BG, stroke=BORDER)
    draw_titlebar(b, ox, oy)
    draw_sidebar(b, ox, oy)
    draw_tab_bar(b, ox, oy)
    draw_pane(b, ox, oy)
    draw_dock_under(b, ox, oy)
    draw_drawer(b, ox, oy)
    draw_rail(b, ox, oy)

    # numbered markers
    marker(b, ox + RAIL_X + 23, oy + 880, 1)
    marker(b, ox + DRAWER_X, oy + 620, 2)
    marker(b, ox + 780, oy + 830, 3)

    # dimension strip
    dy = oy + WIN_H + 30
    b.line(ox, dy, ox + WIN_W, dy, BORDER, 1.0, op=0.9)
    for xx in (ox, ox + DRAWER_X, ox + RAIL_X, ox + WIN_W):
        b.line(xx, dy - 5, xx, dy + 5, BORDER)
    b.mid(ox + DRAWER_X / 2, dy - 16, "底座 1290", 10, MUTED, 400, "middle")
    b.mid(ox + DRAWER_X + DRAWER_W / 2, dy - 16, "430 = 25%", 10, ACCENT, 600, "middle")
    b.mid(ox + RAIL_X + RAIL_W / 2, dy - 16, "46", 9.5, MUTED, 400, "middle")
    b.mid(ox + DRAWER_X + DRAWER_W / 2, dy + 26, "编辑器 / diff 抽屉", 10, ACCENT, 500, "middle")

    # notes column
    nx = 1806
    ny = oy + 4
    b.text(nx, ny + 14, "图例 / LAYERS", 12, ACCENT, 700, ls="1")
    entries = [
        (
            1,
            "L3 · rail 46px",
            [
                "永远在顶层，抽屉不会盖住它。",
                "新增「编辑」按钮：抽屉打开时",
                "高亮，未保存显示红点。",
                "FILES / SEARCH / GIT 在抽屉打开",
                "时变成「切回面板」。",
            ],
        ),
        (
            2,
            "L2 · 抽屉",
            [
                "宽 = 窗口 25%（1720 → 430）。",
                "左缘 12px 圆角 + 1px 边 + 24px 投影。",
                "内容沿用现在的编辑器 / 并排",
                "diff 头部与正文，不重新实现。",
                "右缘停在 rail 左侧。",
            ],
        ),
        (
            3,
            "L1 · 底座",
            [
                "工作区 / 会话 + tab 条 + pane。",
                "抽屉打开时布局宽度完全不变：",
                "终端 PTY 列数不变、不 reflow。",
                "只把右缘盖住（dock 打开时",
                "141px，dock 收起时 430px）。",
            ],
        ),
    ]
    ey = ny + 40
    for n, head, lines in entries:
        marker(b, nx + 9, ey + 9, n)
        b.text(nx + 26, ey + 13, head, 11, TEXT, 700)
        ey += 20
        for line in lines:
            b.text(nx + 26, ey + 10, line, 9.5, MUTED)
            ey += 15
        ey += 12

    b.text(nx, ey + 10, "交互", 11, TEXT, 700)
    ey += 26
    for line in [
        "点抽屉外的底座：只收起，不穿透；",
        "避免误点 agent TUI 的确认项。",
        "点 rail 的「编辑」/ 再点一次：收起。",
        "点头部 »：收起；Esc 保持现在的",
        "「清选区 → 关标签」语义（待定）。",
        "dock 面板仍在底层占 288px，",
        "只是被抽屉遮住。",
    ]:
        b.text(nx, ey + 10, line, 10, MUTED)
        ey += 15

    ey += 18
    b.text(nx, ey + 10, "动效", 11, TEXT, 700)
    ey += 26
    for line in [
        "打开 140ms 从右滑入（主题 [motion]），",
        "关闭 120ms 滑出；只动容器，编辑器",
        "内容不动。reduced-motion / 软件渲染",
        "/ 帧预算超限 → 直接出现。",
    ]:
        b.text(nx, ey + 10, line, 10, MUTED)
        ey += 15

    b.save("fig1-layers.svg")


# --------------------------------------------------------------------------
# fig 2: before / after (pane width unchanged)
# --------------------------------------------------------------------------

def mini_window(b, x, y, mode):
    """900×600 schematic window. mode: 'column' | 'drawer'."""
    W = 900.0
    H = 600.0
    s = W / WIN_W
    title = 18.0
    top = 20.0
    side = 130.0
    rail = 24.0
    dock = 151.0
    b.rect(x, y, W, H, BG, stroke=BORDER)
    # titlebar
    b.rect(x, y, W, title, PANEL)
    b.rect(x + 7, y + 5, 8, 8, ACCENT, rx=2)
    b.text(x + 19, y + 13, "CobDeck", 7.5, TEXT, 600)
    for i, g in enumerate(["—", "□", "×"]):
        b.text(x + W - 26 + i * 10, y + 13, g, 8, MUTED, 400, "middle")

    # sidebar
    b.rect(x, y + title, side, H - title, PANEL)
    b.text(x + 7, y + title + 15, "工作区", 7, MUTED, 600)
    names = ["cob-deck", "cob-site", "infra-notes", "sandbox", "legacy-web"]
    for i, name in enumerate(names):
        ry = y + title + top + i * 15
        if i == 0:
            b.rect(x + 3, ry, side - 6, 13, SEL, rx=2)
        b.circle(x + 8, ry + 6.5, 1.8, WARN if i in (0, 1, 3) else ACCENT)
        b.text(x + 14, ry + 9.5, name, 6.5, TEXT if i == 0 else T2)
    dy = y + title + top + 5 * 15 + 6
    b.line(x + 5, dy, x + side - 5, dy, SEP)
    b.text(x + 7, dy + 12, "会话 · cob-deck", 6.5, MUTED, 600)
    for i, name in enumerate(["侧栏拆分 + 状态聚合", "SSH 重连超时排查", "补 ui/kit row 测试", "评审 PR #412", "重命名 pane header"]):
        ry = dy + 20 + i * 15
        if i == 0:
            b.rect(x + 3, ry, side - 6, 13, HOVER, rx=2)
        b.circle(x + 9, ry + 6.5, 1.6, [DANGER, ACCENT, QUIET, DANGER, QUIET][i])
        b.text(x + 15, ry + 9.5, name, 6, TEXT if i == 0 else T2)

    # content column x
    cx = x + side + 1
    content_w = W - side - 1 - (1 + dock + rail)
    # tab bar
    b.rect(cx, y + title, content_w, top, BG)
    b.rect(cx + 3, y + title + 3, 44, top - 3, PANEL_ALT, rx=2)
    b.text(cx + 8, y + title + 13, "1", 6.5, TEXT, 600)
    b.text(cx + 54, y + title + 13, "+", 8, MUTED)
    # pane well
    py = y + title + top
    ph = H - title - top
    b.rect(cx, py, content_w, ph, BG)
    well_x = cx + 5
    well_y = py + 5
    well_w = content_w - 10
    well_h = ph - 10

    if mode == "column":
        editor_w = 303.0
        pane_w = well_w - editor_w - 1
        dock_w = dock
        # pane
        b.rect(well_x, well_y, pane_w, well_h, CODE_BG)
        b.rect(well_x, well_y, pane_w, 18, PANEL_ALT)
        b.circle(well_x + 8, well_y + 9, 2, ACCENT)
        b.text(well_x + 14, well_y + 12, "Claude Code", 6.5, TEXT, 600)
        for i, line in enumerate(["侧栏拆分 + 状态聚合 · Claude Code", "想创建新文件：", "docs/UI-SHELL-REDESIGN.md", "", "Do you want to create this file?", "❯ 1. Yes", "  2. Yes, and don't ask again", "  3. No", "", "Esc to cancel · Tab to amend"]):
            b.text(well_x + 8, well_y + 34 + i * 14, line, 6, T2 if i else MUTED, 400, family=MONO)
        b.rect(well_x + 4, well_y + 34 + 5 * 14 - 8, pane_w - 26, 14, SEL, rx=1)
        # editor (column)
        ex = well_x + pane_w + 1
        b.rect(ex, well_y, editor_w, well_h, EDITOR)
        b.rect(ex, well_y, editor_w, 18, PANEL)
        b.text(ex + 7, well_y + 12, "pane.rs", 6.5, TEXT, 600)
        b.text(ex + 62, well_y + 12, "diff: app.rs", 6.5, MUTED)
        b.rect(ex, well_y + 18, editor_w, 14, EDITOR)
        b.text(ex + editor_w - 7, well_y + 28, "Rust · UTF-8 · 已保存", 5.5, MUTED, 400, "end")
        for i in range(24):
            y2 = well_y + 42 + i * 13
            if y2 > well_y + well_h - 10:
                break
            b.text(ex + 5, y2, str(i + 1), 5.5, QUIET, 400, "end")
            w2 = 30 + ((i * 37) % 150)
            b.rect(ex + 14, y2 - 6, w2, 4, [T2, MUTED, ACCENT, INFO][i % 4], op=0.75, rx=2)
        # dock
        dx = cx + content_w + 1
        b.rect(dx, well_y, dock_w, well_h, PANEL)
        b.text(dx + 6, well_y + 12, "FILES", 6, MUTED, 600)
        for i, name in enumerate(["apps", "crates", "docs", "scripts", "Cargo.toml", "README.md"]):
            b.text(dx + 6 + (5 if i in (1, 2, 4) else 0), well_y + 28 + i * 14, name, 6, T2)
        # dimension labels
        b.text(well_x + pane_w / 2, y + H - 10, "pane 555", 7, DANGER, 600, "middle")
        b.text(ex + editor_w / 2, y + H - 10, "editor 580", 7, MUTED, 600, "middle")
        b.text(dx + dock_w / 2, y + H - 10, "dock 288", 7, MUTED, 600, "middle")
        # squeeze arrow inside pane
        b.line(well_x + 10, well_y + well_h - 34, well_x + pane_w - 10, well_y + well_h - 34, DANGER, 1.2)
        b.text(well_x + 10, well_y + well_h - 40, "打开文件 → pane 被挤压，PTY reflow", 6.5, DANGER, 600)
    else:
        drawer_w = 225.0
        dock_w = dock
        pane_w = well_w
        # pane (full layout width, right part will be covered)
        b.rect(well_x, well_y, pane_w, well_h, CODE_BG)
        b.rect(well_x, well_y, pane_w, 18, PANEL_ALT)
        b.circle(well_x + 8, well_y + 9, 2, ACCENT)
        b.text(well_x + 14, well_y + 12, "Claude Code", 6.5, TEXT, 600)
        for i, line in enumerate(["侧栏拆分 + 状态聚合 · Claude Code", "想创建新文件：", "docs/UI-SHELL-REDESIGN.md", "", "Do you want to create this file?", "❯ 1. Yes", "  2. Yes, and don't ask again", "  3. No", "", "Esc to cancel · Tab to amend"]):
            b.text(well_x + 8, well_y + 34 + i * 14, line, 6, T2 if i else MUTED, 400, family=MONO)
        b.rect(well_x + 4, well_y + 34 + 5 * 14 - 8, 250, 14, SEL, rx=1)

        # drawer overlays dock + the right edge of the pane
        dx = x + W - rail - drawer_w
        b.rect(dx - 10, well_y + 2, 10, well_h - 4, "#000000", op=0.45)
        b.rect(dx, well_y, drawer_w, well_h, EDITOR, stroke=BORDER)
        b.rect(dx, well_y, drawer_w, 18, PANEL)
        b.text(dx + 7, well_y + 12, "pane.rs", 6.5, TEXT, 600)
        b.text(dx + 52, well_y + 12, "diff: app.rs", 6.5, MUTED)
        b.text(dx + drawer_w - 20, well_y + 12, "»", 8, MUTED)
        b.rect(dx, well_y + 18, drawer_w, 13, EDITOR)
        b.text(dx + drawer_w - 6, well_y + 27, "Rust · UTF-8 · 已保存", 5.2, MUTED, 400, "end")
        for i in range(26):
            y2 = well_y + 40 + i * 13
            if y2 > well_y + well_h - 10:
                break
            b.text(dx + 5, y2, str(i + 1), 5.2, QUIET, 400, "end")
            w2 = 24 + ((i * 31) % 120)
            b.rect(dx + 13, y2 - 6, w2, 4, [T2, MUTED, ACCENT, INFO][i % 4], op=0.8, rx=2)
        # layout width annotation under drawer
        b.line(dx, well_y + well_h - 26, x + W - rail, well_y + well_h - 26, ACCENT, 1.2)
        b.text(dx + 4, well_y + well_h - 31, "drawer 430 = 25%，盖住 dock 288 + pane 141", 6.2, ACCENT, 600)
        # dimension labels
        b.text(x + 142, y + H - 10, "pane 布局宽度 1136（未 resize）", 7, ACCENT, 600)
    # rail
    rx = x + W - rail
    b.rect(rx, y + title, rail, H - title, PANEL)
    b.line(rx, y + title, rx, y + H, BORDER)
    if mode == "drawer":
        b.rect(rx + 2, y + title + 4, rail - 4, 20, ACCENT_BG, rx=3)
        b.text(rx + rail / 2, y + title + 14, "✎", 8, ACCENT, 600, "middle")
        b.text(rx + rail / 2, y + title + 21, "编辑", 5, ACCENT, 500, "middle")
        off = 26
    else:
        off = 4
    for i, g in enumerate(["▤", "⌕", "⑂"]):
        b.text(rx + rail / 2, y + title + off + 4 + i * 18, g, 8, MUTED, 400, "middle")
    b.text(rx + rail / 2, y + H - 12, "⚙", 8, MUTED, 400, "middle")


def fig2():
    W = 2040
    H = 800
    b = B(W, H, "#070a0f")
    b.text(40, 34, "打开文件 / diff 时，pane 是否被挤压？", 18, TEXT, 700)
    b.text(
        40,
        58,
        "宽度数字取 1720px 窗口的真实值；左图为现状，右图为抽屉方案（示意图，不是截图）",
        11,
        MUTED,
    )

    # captions
    b.text(40, 96, "现在 · 编辑器是布局里的一列", 12.5, DANGER, 700)
    b.text(1060, 96, "方案 · 编辑器 / diff 是右侧浮层", 12.5, ACCENT, 700)
    mini_window(b, 40, 112, "column")
    mini_window(b, 1060, 112, "drawer")

    # under-window notes
    ly = 750
    b.text(40, ly, "打开文件：pane 1136 → 555，PTY 宽度变化 → 终端 reflow；", 10.5, DANGER)
    b.text(40, ly + 18, "从 GIT 直接开 diff 也会展开这一列；dock 的可用宽度同时被压小。", 10.5, DANGER)
    b.text(40, ly + 36, "编辑器宽度可拖，但拖的是布局宽度，拖动时终端持续 reflow；diff 只能在同列并排。", 10.5, MUTED)

    b.text(1060, ly, "打开文件：pane 布局宽度仍是 1136，终端 PTY 列数不变；", 10.5, ACCENT)
    b.text(1060, ly + 18, "抽屉 430（25%）浮在上层：dock 288 全被盖住，另盖 pane 141px。", 10.5, ACCENT)
    b.text(1060, ly + 36, "点底座任意处收起；rail 的「编辑」按钮随时再打开。", 10.5, MUTED)

    b.save("fig2-before-after.svg")




# --------------------------------------------------------------------------
# fig 3: slide-in motion (4 frames)
# --------------------------------------------------------------------------

def motion_panel(b, x, y, progress, label):
    W, H = 380.0, 280.0
    rail = 14.0
    drawer_w = 95.0
    idx = int(progress * 100)
    cid = f"clip{idx}"
    b.raw(
        f'<clipPath id="{cid}"><rect x="{x:.2f}" y="{y:.2f}" width="{W:.2f}" height="{H:.2f}"/></clipPath>'
    )
    b.rect(x, y, W, H, BG, stroke=BORDER)
    b.raw(f'<g clip-path="url(#{cid})">')
    # pane / content, fixed full width (nothing reflows)
    b.rect(x + 6, y + 6, W - 12, H - 12, CODE_BG)
    b.rect(x + 6, y + 6, W - 12, 18, PANEL_ALT)
    b.circle(x + 14, y + 15, 2, ACCENT)
    b.text(x + 20, y + 18, "Claude Code", 6.5, TEXT, 600)
    for i in range(9):
        ly = y + 36 + i * 17
        w = 70 + ((i * 47) % 180)
        b.rect(x + 14, ly, w, 4, [T2, MUTED, ACCENT, INFO][i % 4], op=0.7, rx=2)
    # drawer
    rail_x = x + W - rail
    dx = rail_x - drawer_w + (1.0 - progress) * drawer_w
    # left shadow
    b.rect(dx - 12, y + 2, 12, H - 4, "#000000", op=0.45 * progress)
    b.rect(dx, y + 2, drawer_w, H - 4, EDITOR, stroke=BORDER)
    b.rect(dx, y + 2, drawer_w, 16, PANEL)
    b.text(dx + 6, y + 13, "pane.rs", 5.8, TEXT, 600)
    b.text(dx + drawer_w - 8, y + 13, "»", 7, MUTED, 400, "middle")
    for i in range(13):
        ly = y + 30 + i * 14
        b.text(dx + 4, ly, str(i + 1), 4.8, QUIET, 400, "end")
        w = 22 + ((i * 29) % 44)
        b.rect(dx + 9, ly - 5, w, 3.2, [T2, MUTED, ACCENT, INFO][i % 4], op=0.75, rx=1.6)
    # rail on top
    b.rect(rail_x, y + 2, rail, H - 4, PANEL)
    b.line(rail_x, y + 2, rail_x, y + H - 2, BORDER)
    if progress >= 1.0:
        b.rect(rail_x + 1.5, y + 6, rail - 3, 14, ACCENT_BG, rx=2)
        b.text(rail_x + rail / 2, y + 15, "✎", 6, ACCENT, 600, "middle")
    else:
        b.text(rail_x + rail / 2, y + 15, "▤", 6, MUTED, 400, "middle")
    b.text(rail_x + rail / 2, y + 38, "⌕", 6, MUTED, 400, "middle")
    b.text(rail_x + rail / 2, y + 58, "⑂", 6, MUTED, 400, "middle")
    b.raw("</g>")
    b.text(x + W / 2, y + H + 20, label, 10, ACCENT if progress >= 1.0 else MUTED, 600, "middle")


def fig3():
    W, H = 1720, 480
    b = B(W, H, "#070a0f")
    b.text(40, 34, "开启动效：只滑容器，编辑器内容不动", 18, TEXT, 700)
    b.text(
        40,
        58,
        "translateX(430 → 0) · 140ms · ease-out quint（主题 [motion] 的 duration）；关闭 120ms 反向滑出",
        10.5,
        MUTED,
    )
    frames = [(0.0, "0ms · 关闭"), (0.45, "40ms"), (0.9, "90ms"), (1.0, "140ms · 落位")]
    for i, (p, label) in enumerate(frames):
        motion_panel(b, 40 + i * 420, 84, p, label)
    # time arrow
    b.line(40, 412, 1600, 412, BORDER_SOFT)
    b.text(1600, 408, "time →", 8.5, QUIET, 400, "end")
    b.text(
        40,
        448,
        "reduced-motion / 软件渲染 / 帧预算超限：直接显示最后一帧；拖动调宽与滚动不做动画。",
        10,
        MUTED,
    )
    b.save("fig3-motion.svg")


# --------------------------------------------------------------------------
# fig 4: editor covers the terminal pane well (v2, red-box revision)
# --------------------------------------------------------------------------

DIFF_ROWS = [
    # (left_no, left, right_no, right, kind)
    (1, "use gpui::{div, px, Context};", 1, "use gpui::{div, px, Context};", "context"),
    (2, "", 2, "", "context"),
    (3, "pub(super) fn render_editor_panel(", 3, "pub(super) fn render_editor(", "modified"),
    (4, "    &self,", 4, "    &self,", "context"),
    (5, "    window: &mut Window,", 5, "    window: &mut Window,", "context"),
    (6, "    cx: &mut Context<Self>,", 6, "    cx: &mut Context<Self>,", "context"),
    (7, ") -> AnyElement {", 7, ") -> AnyElement {", "context"),
    (8, "    let width = self.editor_panel_width(", 8, "    let width = self.editor_width(", "modified"),
    (9, "        logical_window_size(window).0,", 9, "        logical_window_size(window).0,", "context"),
    (10, "    );", 10, "    );", "context"),
    (11, "", 11, "", "context"),
    (12, "    div()", 12, "    div()", "context"),
    (13, "        .relative()", None, "", "removed"),
    (14, "        .h_full()", None, "", "removed"),
    (15, "        .flex()", 13, "        .absolute()", "added"),
    (16, "        .flex_row()", 14, "        .top(px(TITLEBAR_HEIGHT))", "added"),
    (17, "        .flex_shrink_0()", 15, "        .left(px(SIDEBAR_WIDTH))", "added"),
    (18, "        .child(div().w(px(SPLITTER_WIDTH)))", 16, "        .right(px(DOCK_RAIL_WIDTH))", "added"),
    (19, "        .child(div().w(px(width)))", 17, "        .occlude()", "added"),
    (20, "        .child(self.render_editor(window, cx))", 18, "        .child(self.render_editor(window, cx))", "context"),
    (21, "        .into_any_element()", 19, "        .into_any_element()", "context"),
    (22, "}", 20, "}", "context"),
    (23, "", 21, "", "context"),
    (24, "// The panel used to take layout width.", 22, "// The overlay covers the pane well only.", "modified"),
    (25, "// Opening it squeezed the terminal.", 23, "// FILES and the sidebar stay visible.", "modified"),
]


def draw_diff(b, x, y, w, h):
    split = 24.0
    half = (w - split) / 2.0
    right_x = x + half + split
    head_h = 26.0
    row_h = 22.0
    b.rect(x, y, w, h, CODE_BG)
    # column header
    b.rect(x, y, w, head_h, PANEL)
    b.text(x + 34, y + 17, "Index", 10, MUTED, 600)
    b.text(x + half + split + 34, y + 17, "Working tree", 10, ACCENT, 600)
    b.line(x, y + head_h, x + w, y + head_h, BORDER)
    b.line(x + half + split / 2, y + head_h, x + half + split / 2, y + h, BORDER_SOFT)
    b.line(x + half, y, x + half, y + h, BORDER_SOFT)
    b.line(right_x, y, right_x, y + h, BORDER_SOFT)
    # split handle down the middle
    b.rect(x + half, y + head_h, split, h - head_h, PANEL)
    for i, (lno, ltext, rno, rtext, kind) in enumerate(DIFF_ROWS):
        top = y + head_h + i * row_h
        if top + row_h > y + h:
            break
        lbg = {
            "removed": RED_BG,
            "modified": "#2b1d22",
        }.get(kind)
        rbg = {
            "added": GREEN_BG,
            "modified": "#163028",
        }.get(kind)
        if lbg:
            b.rect(x, top, half, row_h, lbg)
        if rbg:
            b.rect(right_x, top, half, row_h, rbg)
        if kind == "modified":
            # changed-character highlight sits behind the text
            b.rect(x + 40 + est_w(ltext[:8], 9.8), top + 4, 46, 14, "#452730", rx=1)
            b.rect(right_x + 40 + est_w(rtext[:8], 9.8), top + 4, 46, 14, "#1f4a37", rx=1)
        if lno is not None:
            b.text(x + 30, top + 15, str(lno), 8.5, QUIET, 400, "end")
            b.text(x + 40, top + 15, ltext, 9.8, T2, family=MONO)
        else:
            b.text(x + 40, top + 15, "⋯", 9.5, QUIET, family=MONO)
        if rno is not None:
            b.text(right_x + 30, top + 15, str(rno), 8.5, QUIET, 400, "end")
            b.text(right_x + 40, top + 15, rtext, 9.8, T2, family=MONO)
        else:
            b.text(right_x + 40, top + 15, "⋯", 9.5, QUIET, family=MONO)
        b.line(x, top + row_h, x + w, top + row_h, SEP, 0.6)
    # revert arrow on the first changed row
    b.text(x + half + split / 2, y + head_h + 2 * row_h + 14, "→", 10, ACCENT, 600, "middle")
    # scrollbar
    b.rect(x + w - 7, y + 30, 3, 140, BORDER, rx=1.5)


STRIP_W = 181.0  # window 25% minus the 248px sidebar and its 1px seam


def draw_terminal_strip(b, ox, oy):
    """The visible left slice of the pane grid, left of the editor overlay."""
    x = ox + SIDEBAR_W + SEAM
    y = oy + TITLE_H + TOP_BAR_H
    w = STRIP_W
    h = WIN_H - TITLE_H - TOP_BAR_H
    b.rect(x, y, w, h, CODE_BG)
    # the left edge of the top-left pane header
    b.rect(x, y, w, 30, PANEL_ALT)
    b.circle(x + 12, y + 15, 3, ACCENT)
    b.text(x + 20, y + 19, "Claude Code", 10.5, TEXT, 600)
    # the left slice of the terminal, clipped by the editor
    tx = x + 10
    ty = y + 54
    lines = [
        ("PS D:\\workspace\\cob-deck>", T2),
        ("", T2),
        ("● Claude Code", MUTED),
        ("侧栏拆分 + 状态聚合", MUTED),
        ("docs/UI-SHELL.md", INFO),
        ("", T2),
        ("Do you want to create", T2),
        ("❯ 1. Yes", ACCENT),
        ("  2. Yes, and don't", MUTED),
        ("  3. No", MUTED),
        ("", T2),
        ("Esc to cancel", FAINT),
        ("✳ 正在分析 pane", MUTED),
        ("  ⎿ 已读取 app.rs", FAINT),
        ("  ⎿ 已读取 editor/", FAINT),
    ]
    for i, (text, color) in enumerate(lines):
        ly = ty + i * 20
        if ly > y + h - 70:
            break
        if text.startswith("❯"):
            b.rect(x + 4, ly - 13, w - 8, 20, SEL, rx=2)
        if text:
            b.text(tx, ly, text, 9.5, color, family=MONO)
    # status + prompt at the bottom of the visible slice
    pill(b, x + 8, y + h - 54, 150, 20, WARN, WARN_BG, "等待确认 · 12s", 9)
    b.text(tx, y + h - 22, "❯", 11, ACCENT, 600, family=MONO)
    b.rect(tx + 14, y + h - 30, 6, 13, ACCENT, op=0.85)
    # the editor's shadow will be painted over the right edge


def draw_editor_overlay(b, ox, oy):
    x = ox + SIDEBAR_W + SEAM + STRIP_W  # 430 = window left quarter
    y = oy + TITLE_H  # aligns with the pane tab row (covers it)
    w = 1720 - SIDEBAR_W - SEAM - STRIP_W - (DOCK_W + 1 + RAIL_W)  # 955
    h = WIN_H - TITLE_H  # 970
    # left shadow over the terminal strip
    b.raw(
        f'<defs><linearGradient id="overlayShadow" x1="0" y1="0" x2="1" y2="0">'
        f'<stop offset="0" stop-color="#000000" stop-opacity="0"/>'
        f'<stop offset="1" stop-color="#000000" stop-opacity="0.55"/>'
        f"</linearGradient></defs>"
    )
    b.rect(x - 34, y + 8, 34, h - 16, "url(#overlayShadow)")
    b.rect(x - 8, y + 4, 8, h - 8, "#000000", op=0.28)
    # panel
    d = (
        f"M {x + 12:.2f} {y:.2f} L {x + w:.2f} {y:.2f} L {x + w:.2f} {y + h:.2f} "
        f"L {x + 12:.2f} {y + h:.2f} Q {x:.2f} {y + h:.2f} {x:.2f} {y + h - 12:.2f} "
        f"L {x:.2f} {y + 12:.2f} Q {x:.2f} {y:.2f} {x + 12:.2f} {y:.2f} Z"
    )
    b.path(d, EDITOR, BORDER, 1.0)
    # tab strip
    b.rect(x + 12, y, w - 12, TOP_BAR_H, PANEL)
    b.line(x + 12, y + TOP_BAR_H, x + w, y + TOP_BAR_H, BORDER_SOFT)
    tabs = [("app.rs", 92, False), ("diff: app.rs", 112, True)]
    tx = x + 12
    for label, tw, active in tabs:
        if active:
            b.rect(tx, y + 4, tw, TOP_BAR_H - 4, EDITOR, rx=3)
            b.line(tx + 10, y + TOP_BAR_H - 1, tx + tw - 10, y + TOP_BAR_H - 1, ACCENT, 2)
        b.text(tx + 10, y + 21, label, 10.5, TEXT if active else MUTED, 500)
        close_x(b, tx + tw - 16, y + 13, 7, MUTED)
        tx += tw + 2
    b.text(x + w - 56, y + 21, "▾", 11, MUTED, 400, "middle")
    b.text(x + w - 26, y + 21, "»", 13, MUTED, 400, "middle")
    b.line(x + w - 68, y + 9, x + w - 68, y + 25, BORDER)

    # diff header
    hy = y + TOP_BAR_H
    b.rect(x + 12, hy, w - 12, 46, EDITOR)
    b.line(x + 12, hy + 46, x + w, hy + 46, BORDER)
    b.text(x + 20, hy + 20, "src/pane.rs", 11.5, TEXT, 600)
    b.text(x + 20, hy + 36, "Index → Working tree · +12 −4", 9.5, MUTED)
    b.text(x + w - 168, hy + 20, "↑  2 / 5  ↓", 10, T2, 500)
    b.text(x + w - 188, hy + 36, "F7 / Shift+F7", 8.5, QUIET)
    b.rect(x + w - 92, hy + 12, 38, 20, ACCENT_BG, rx=3)
    b.mid(x + w - 73, hy + 22, "全屏", 9, ACCENT, 500, "middle")
    b.text(x + w - 38, hy + 24, "×", 12, MUTED, 400, "middle")

    # body
    by = hy + 46
    draw_diff(b, x + 12, by, w - 12, y + h - by)

    # right seam against the dock
    b.line(x + w, y, x + w, y + h, BORDER)


def fig4():
    W = 2080
    H = 1180
    b = B(W, H, "#070a0f")
    b.text(40, 34, "编辑器对齐 pane tab，左侧底层加暗化 + 投影（v4）", 18, TEXT, 700)
    b.text(
        40,
        58,
        "顶到标题栏下沿 30；tab 行与 pane tab 对齐；左侧 sidebar + 终端条是底层：30% 暗化 + 投影，点一下只收起",
        11,
        MUTED,
    )
    ox, oy = 40, 96
    b.rect(ox, oy, WIN_W, WIN_H, BG, stroke=BORDER)
    draw_titlebar(b, ox, oy)
    draw_sidebar(b, ox, oy)
    draw_tab_bar(b, ox, oy)
    draw_terminal_strip(b, ox, oy)
    draw_dock_under(b, ox, oy)
    draw_rail(b, ox, oy)

    # the bottom layer: the editor is open, so the left region is recessed
    b.rect(ox, oy + TITLE_H, 430, WIN_H - TITLE_H, "#000000", op=0.30)

    draw_editor_overlay(b, ox, oy)

    # click-to-dismiss callout on the dimmed sidebar
    sx, sy = ox + 14, oy + 620
    b.rect(sx, sy, 184, 54, "#0b1119", rx=6, stroke=ACCENT_BORDER)
    b.text(sx + 12, sy + 20, "点左侧：只收起", 11, ACCENT, 700)
    b.text(sx + 12, sy + 36, "底层不可操作，点一下回终端", 8.5, MUTED)
    b.line(sx + 184, sy + 27, ox + SIDEBAR_W, sy + 27, ACCENT_BORDER, 1.0, dash="3 2")

    marker(b, ox + SIDEBAR_W + SEAM + STRIP_W / 2, oy + 700, 1)
    marker(b, ox + DOCK_X + 24, oy + 22, 2)
    marker(b, ox + SIDEBAR_W + SEAM + STRIP_W + 24, oy + TITLE_H + 20, 3)

    # dimensions
    dy = oy + WIN_H + 30
    b.line(ox, dy, ox + WIN_W, dy, BORDER)
    for xx in (ox, ox + SIDEBAR_W, ox + SIDEBAR_W + SEAM, ox + 430, ox + 1385, ox + 1386, ox + WIN_W - 46, ox + WIN_W):
        b.line(xx, dy - 5, xx, dy + 5, BORDER)
    b.mid(ox + SIDEBAR_W / 2, dy - 16, "248", 10, MUTED, 400, "middle")
    b.mid(ox + SIDEBAR_W + SEAM + STRIP_W / 2, dy - 16, "终端条 181", 9.5, WARN, 600, "middle")
    b.mid(ox + 430 + 955 / 2, dy - 16, "编辑器 / diff 955 × 970", 10, ACCENT, 600, "middle")
    b.mid(ox + 1386 + DOCK_W / 2, dy - 16, "FILES 288", 10, MUTED, 400, "middle")
    b.mid(ox + WIN_W - 23, dy - 16, "46", 9.5, MUTED, 400, "middle")
    b.mid(ox + 430 + 955 / 2, dy + 26, "编辑器顶 30（标题栏下沿）· 高 970 · 左侧底层 430 = 30% 暗化 + 投影", 10, ACCENT, 500, "middle")

    # notes
    nx = 1806
    ny = oy + 4
    b.text(nx, ny + 14, "图例 / V4", 12, ACCENT, 700, ls="1")
    entries = [
        (
            1,
            "左侧底层：暗化 + 投影",
            [
                "sidebar + 终端条 + 左侧 tab 段统一 30%",
                "暗化；编辑器左投影压在接缝上。",
                "点击只收起、不穿透：底层不可操作，",
                "也避免误点 agent 的确认项。",
                "终端仍在跑，PTY 宽度不变。",
            ],
        ),
        (
            2,
            "FILES 不变",
            [
                "288 + rail 46 常驻；宽度/位置/交互",
                "都不动。点文件一步换内容；点 GIT",
                "文件直接开 diff。编辑器 955 宽，",
                "并排 diff 每侧约 440。",
            ],
        ),
        (
            3,
            "顶部对齐 pane tab，高度 +34",
            [
                "编辑器顶 = 标题栏下沿 30；自己的 tab",
                "行 30–64 与 pane tab 对齐（盖住右侧；",
                "左侧 181 的 tab 段在暗化层下）。",
                "高度从 936 变为 970；diff 正文多 34。",
            ],
        ),
    ]
    ey = ny + 40
    for n, head, lines in entries:
        marker(b, nx + 9, ey + 9, n)
        b.text(nx + 26, ey + 13, head, 11, TEXT, 700)
        ey += 20
        for line in lines:
            b.text(nx + 26, ey + 10, line, 10, MUTED)
            ey += 15
        ey += 12

    b.text(nx, ey + 10, "收起 / 切换", 11, TEXT, 700)
    ey += 26
    for line in [
        "点左侧任意处：只收起，不切 workspace；",
        "点头部 » / rail「编辑」：收起 / 打开；",
        "关闭最后一个标签：回终端；",
        "FILES / rail 保持亮，点文件照常。",
    ]:
        b.text(nx, ey + 10, line, 10, MUTED)
        ey += 15

    ey += 18
    b.text(nx, ey + 10, "动效", 11, TEXT, 700)
    ey += 26
    for line in [
        "140ms 从 FILES 后滑入，关闭 120ms；",
        "左侧暗化层随编辑器淡入 / 淡出；",
        "只动容器；reduced-motion / 软件渲染",
        "/ 帧预算超限 → 直接出现。",
    ]:
        b.text(nx, ey + 10, line, 10, MUTED)
        ey += 15

    ey += 18
    b.text(nx, ey + 10, "1/4 的口径", 11, TEXT, 700)
    ey += 26
    for line in [
        "当前按红框位置取「窗口左侧 1/4」：",
        "终端条 181，编辑器 955。",
        "如果你说的是「pane 宽度的 1/4」：",
        "终端条 284，编辑器 852，左缘再右移。",
        "两种都只改一个比例常量。",
    ]:
        b.text(nx, ey + 10, line, 10, MUTED)
        ey += 15

    b.save("fig4-pane-overlay.svg")


if __name__ == "__main__":
    fig1()
    fig2()
    fig3()
    fig4()
