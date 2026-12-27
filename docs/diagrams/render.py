#!/usr/bin/env python3
"""Draws the architecture diagrams as SVG and prints them to docs/architecture.pdf.

Standard library only. The PDF step needs Google Chrome or Chromium (headless);
set CHROME to its path if it is not found. Run from anywhere:

    python3 docs/diagrams/render.py
"""

import html
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
DOCS = HERE.parent

FONT = "-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif"
STYLES = {
    # fill, stroke
    "comp": ("#eef2ff", "#4f46e5"),
    "ext": ("#f0fdf4", "#16a34a"),
    "file": ("#fffbeb", "#d97706"),
    "err": ("#fef2f2", "#dc2626"),
    "note": ("#f8fafc", "#64748b"),
    "step": ("#f8fafc", "#334155"),
}


class Svg:
    def __init__(self, name, w, h):
        self.name, self.w, self.h = name, w, h
        self.parts = []

    def box(self, x, y, w, h, lines, style="step"):
        fill, stroke = STYLES[style]
        self.parts.append(
            f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="8" '
            f'fill="{fill}" stroke="{stroke}" stroke-width="1.5"/>'
        )
        lh = 17
        top = y + h / 2 - (len(lines) - 1) * lh / 2
        for i, line in enumerate(lines):
            bold = i == 0
            # Rough width check so text never spills out of its box.
            est = len(line) * (8.0 if bold else 7.0)
            assert est <= w - 12, f"{self.name}: '{line}' too wide for box w={w}"
            weight = ' font-weight="600"' if bold else ""
            size = 14 if bold else 13
            self.parts.append(
                f'<text x="{x + w / 2}" y="{top + i * lh}" text-anchor="middle" '
                f'dominant-baseline="middle" font-size="{size}"{weight}>{html.escape(line)}</text>'
            )

    def frame(self, x, y, w, h, label):
        self.parts.append(
            f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="12" fill="none" '
            f'stroke="#94a3b8" stroke-width="1.5" stroke-dasharray="6 4"/>'
            f'<text x="{x + 14}" y="{y + 20}" font-size="13" font-weight="600" fill="#475569">'
            f"{html.escape(label)}</text>"
        )

    def line(self, pts, label=None, at=None, dashed=False, head=True):
        d = " ".join(f"{x},{y}" for x, y in pts)
        dash = ' stroke-dasharray="5 4"' if dashed else ""
        mark = ' marker-end="url(#arrow)"' if head else ""
        self.parts.append(
            f'<polyline points="{d}" fill="none" stroke="#334155" stroke-width="1.5"{dash}{mark}/>'
        )
        if label:
            if at is None:
                (x1, y1), (x2, y2) = pts[len(pts) // 2 - 1], pts[len(pts) // 2]
                at = ((x1 + x2) / 2, (y1 + y2) / 2 - 8)
            self.text(at[0], at[1], label)

    def text(self, x, y, s, anchor="middle", size=12, color="#334155", bold=False):
        weight = ' font-weight="600"' if bold else ""
        self.parts.append(
            f'<text x="{x}" y="{y}" text-anchor="{anchor}" dominant-baseline="middle" '
            f'font-size="{size}" fill="{color}"{weight} stroke="#ffffff" stroke-width="4" '
            f'paint-order="stroke">{html.escape(s)}</text>'
        )

    def render(self):
        return (
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.w} {self.h}" '
            f'width="{self.w}" height="{self.h}" font-family="{FONT}" fill="#0f172a">\n'
            '<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" '
            'markerHeight="7" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" '
            'fill="#334155"/></marker></defs>\n'
            f'<rect width="{self.w}" height="{self.h}" fill="#ffffff"/>\n'
            + "\n".join(self.parts)
            + "\n</svg>\n"
        )


def overview():
    s = Svg("overview", 980, 560)
    s.box(20, 80, 150, 56, ["config.yaml", "the only state"], "file")
    s.box(20, 215, 150, 56, ["Clients", "HTTP or HTTPS"], "ext")
    s.box(20, 430, 150, 56, ["Prometheus", "or an operator"], "ext")
    s.frame(200, 40, 580, 500, "locci-proxy process")
    s.box(220, 195, 160, 96, ["Proxy listener", "server.bind_address", "plain TCP or TLS"], "comp")
    s.box(410, 120, 180, 60, ["LbProxy", "mode: load_balancer"], "comp")
    s.box(410, 205, 180, 90, ["GatewayProxy", "mode: api_gateway", "routes, middlewares"], "comp")
    s.box(615, 150, 145, 110, ["Upstream pools", "one per group", "round robin"], "comp")
    s.box(615, 300, 145, 64, ["Health checks", "TCP or HTTP GET"], "comp")
    s.box(220, 335, 160, 56, ["SIGHUP handler", "reload_from_file"], "comp")
    s.box(410, 330, 180, 70, ["ServiceManager", "live config + state", "(ArcSwap)"], "comp")
    s.box(220, 440, 160, 70, ["Control API", "GET /api/v1/*", "read-only"], "comp")
    s.box(410, 450, 180, 56, ["Metrics registry", "Prometheus format"], "comp")
    s.text(895, 112, "Upstream servers", bold=True, size=13)
    for i, y in enumerate([130, 195, 260]):
        s.box(830, y, 130, 48, [f"server {i + 1}", "host:port"], "ext")

    s.line([(170, 243), (220, 243)])
    s.line([(380, 220), (410, 160)], "one of", at=(402, 196))
    s.line([(380, 250), (410, 250)])
    s.line([(590, 150), (615, 180)])
    s.line([(590, 250), (615, 230)])
    s.line([(760, 190), (830, 154)])
    s.line([(760, 205), (830, 219)])
    s.line([(760, 220), (830, 284)])
    s.line([(687, 300), (687, 262)], "marks up/down", at=(687, 282))
    s.line([(760, 340), (895, 340), (895, 310)], "probe", at=(830, 330), dashed=True)
    s.line([(170, 100), (300, 100), (300, 193)], "read at startup", at=(250, 90), dashed=True)
    s.line([(170, 120), (192, 120), (192, 363), (218, 363)], dashed=True)
    s.text(150, 315, "re-read on SIGHUP", size=11)
    s.line([(380, 363), (410, 363)])
    s.line([(500, 330), (500, 297)], "atomic swap", at=(540, 314), dashed=True)
    s.line([(380, 462), (396, 462), (396, 388), (408, 388)], "reads", at=(396, 425))
    s.line([(380, 490), (410, 480)])
    s.line([(170, 458), (220, 470)], "scrape", at=(195, 448))
    return s


def gateway():
    s = Svg("gateway", 980, 930)
    x, w, cx = 250, 400, 450
    steps = [
        (20, 60, ["Request arrives on the listener", "new_ctx: request id (UUID v4), state snapshot"]),
        (130, 70, ["Match a route", "longest pattern first, path and method must match"]),
        (270, 70, ["Run the route's middlewares in order", "rate_limit, auth, cors"]),
        (420, 60, ["Pick an upstream server", "route.upstream pool, round robin, healthy only"]),
        (520, 80, ["Rewrite the upstream request", "x-request-id, Host = sni for TLS upstreams,", "origin-form URI, strip_prefix, query kept"]),
        (640, 60, ["Forward to the upstream", "connect and read timeouts (route timeout_secs wins)"]),
        (740, 60, ["Send the response", "cors: access-control-allow-origin, vary: Origin"]),
        (840, 60, ["Log and record metrics", "request_id, status, duration_ms; every outcome"]),
    ]
    for y, h, lines in steps:
        s.box(x, y, w, h, lines)
    for (y1, h1, _), (y2, _, _) in zip(steps, steps[1:]):
        s.line([(cx, y1 + h1), (cx, y2)])
    sx, sw = 720, 240
    side = [
        (112, 44, ["404 Not Found", "no route path matches"], (650, 150)),
        (164, 44, ["405 + Allow header", "path matches, method does not"], (650, 180)),
        (236, 40, ["429 Too Many Requests", "rate_limit bucket empty"], (650, 285)),
        (284, 40, ["401 Unauthorized", "auth: no valid HS256 JWT"], (650, 305)),
        (332, 40, ["204 preflight answer", "cors: OPTIONS + request-method"], (650, 325)),
        (426, 44, ["500 Internal Server Error", "no healthy server in the pool"], (650, 450)),
        (648, 44, ["502 Bad Gateway", "connect or read failure"], (650, 670)),
    ]
    for y, h, lines, (ax, ay) in side:
        s.box(sx, y, sw, h, lines, "err")
        s.line([(ax, ay), (sx, y + h / 2)])
    s.text(60, 40, "api_gateway", anchor="start", size=13, bold=True)
    s.text(60, 60, "request lifecycle", anchor="start", size=12)
    s.text(60, 330, "stops early", anchor="start", size=12, color="#dc2626")
    s.text(60, 348, "on the right", anchor="start", size=12, color="#dc2626")
    return s


def load_balancer():
    s = Svg("load_balancer", 980, 470)
    s.text(20, 24, "Request path", anchor="start", size=13, bold=True)
    s.box(20, 60, 120, 80, ["Client"], "ext")
    s.box(180, 60, 200, 80, ["LbProxy", "request id,", "state snapshot"], "comp")
    s.box(420, 60, 180, 80, ["Select a server", "round robin,", "healthy only"], "comp")
    s.box(630, 52, 190, 96, ["Rewrite request", "x-request-id,", "origin-form URI,", "Host = sni (TLS)"], "comp")
    for i, y in enumerate([40, 100, 160]):
        s.box(850, y, 110, 44, [f"server {i + 1}"], "ext")
    s.line([(140, 100), (180, 100)])
    s.line([(380, 100), (420, 100)])
    s.line([(600, 100), (630, 100)])
    s.line([(820, 90), (850, 62)])
    s.line([(820, 100), (850, 122)])
    s.line([(820, 110), (850, 182)])

    s.text(20, 250, "Health checks (when health_check is set)", anchor="start", size=13, bold=True)
    s.box(180, 280, 200, 80, ["Every interval_secs", "one background task", "per pool"], "comp")
    s.box(420, 280, 220, 80, ["Probe each server", "TCP connect, or HTTP GET", "health_check.path"], "comp")
    s.box(680, 280, 220, 80, ["Mark healthy / unhealthy", "unhealthy servers leave", "the rotation until healthy"], "comp")
    s.line([(380, 320), (420, 320)])
    s.line([(640, 320), (680, 320)])
    s.line([(790, 280), (790, 230), (510, 230), (510, 142)], "selection reads health", at=(650, 220))
    s.line([(790, 360), (790, 400), (280, 400), (280, 362)], "repeat", at=(535, 392))
    s.text(20, 440, "Without health_check every server stays in the rotation: a dead server shows up as 502s.", anchor="start", size=12)
    return s


def hot_reload():
    s = Svg("hot_reload", 980, 680)
    cols = [
        (80, ["Operator"], "ext"),
        (240, ["SIGHUP task"], "comp"),
        (410, ["ServiceManager"], "comp"),
        (580, ["config.yaml"], "file"),
        (750, ["Proxy state", "(ArcSwap)"], "comp"),
        (900, ["Requests"], "ext"),
    ]
    for cx, lines, style in cols:
        s.box(cx - 70, 16, 140, 48, lines, style)
        s.line([(cx, 64), (cx, 660)], dashed=True, head=False)
    X = {name[0]: cx for cx, name, _ in cols}
    op, sig, mgr, cfg, st, rq = (X[k] for k in ["Operator", "SIGHUP task", "ServiceManager", "config.yaml", "Proxy state", "Requests"])
    s.line([(op, 96), (cfg, 96)], "1. edit the yaml", at=((op + cfg) / 2, 86))
    s.line([(op, 136), (sig, 136)], "2. kill -HUP <pid>", at=((op + sig) / 2, 126))
    s.line([(sig, 176), (mgr, 176)], "3. reload_from_file(path)", at=((sig + mgr) / 2, 166))
    s.line([(mgr, 216), (cfg, 216)], "4. read and parse", at=((mgr + cfg) / 2, 206))
    s.line([(cfg, 250), (mgr, 250)], "UnifiedConfig", at=((mgr + cfg) / 2, 240), dashed=True)
    s.box(290, 274, 250, 46, ["5. keep running values", "mode, server, logging, control_api"], "note")
    s.box(290, 332, 250, 46, ["6. pools: reuse unchanged", "(health kept), build changed ones"], "note")
    s.box(290, 390, 250, 46, ["7. build and validate state", "routes, regex, middlewares"], "note")
    s.box(830, 300, 140, 62, ["in flight", "keep the snapshot", "they started with"], "note")
    s.frame(150, 456, 680, 180, "alt")
    s.line([(mgr, 496), (sig, 496)], "invalid: error", at=((sig + mgr) / 2, 486), dashed=True)
    s.text(sig + 10, 516, "logs \"reload failed, keeping current config\"; nothing changes", anchor="start", size=12)
    s.parts.append('<line x1="150" y1="540" x2="830" y2="540" stroke="#94a3b8" stroke-dasharray="6 4"/>')
    s.text(166, 556, "valid", anchor="start", size=12, color="#475569", bold=True)
    s.line([(mgr, 580), (st, 580)], "8. store new state (atomic swap)", at=((mgr + st) / 2, 570))
    s.line([(mgr, 612), (mgr + 40, 612), (mgr + 40, 624), (mgr + 2, 624)], "9. store new config", at=(mgr + 110, 610))
    s.line([(st, 600), (rq, 600)], "new requests", at=((st + rq) / 2, 590), dashed=True)
    return s


DIAGRAMS = [
    (overview, "System overview",
     "One process, one mode. The yaml file is read at startup and on SIGHUP; nothing else changes proxy state."),
    (gateway, "api_gateway request lifecycle",
     "Each step is a Pingora ProxyHttp hook in src/services/gateway.rs. Red boxes end the request early."),
    (load_balancer, "load_balancer request flow and health checks",
     "No routing and no middlewares: every request goes to the next healthy server of one upstream group."),
    (hot_reload, "Hot reload on SIGHUP",
     "Build first, swap second: a bad file never reaches the running proxy."),
]


def version():
    for line in (DOCS.parent / "Cargo.toml").read_text().splitlines():
        if line.startswith("version = "):
            return "v" + line.split('"')[1]
    return ""


def find_chrome():
    for c in [os.environ.get("CHROME"), "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
              "google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]:
        if c and (Path(c).is_file() or shutil.which(c)):
            return c
    return None


def main():
    pages = []
    for fn, title, caption in DIAGRAMS:
        svg = fn()
        body = svg.render()
        (HERE / f"{svg.name}.svg").write_text(body)
        pages.append(f'<section><h2>{html.escape(title)}</h2>{body}<p>{html.escape(caption)}</p></section>')
        print(f"wrote docs/diagrams/{svg.name}.svg")

    doc = (
        "<!DOCTYPE html><html><head><meta charset='utf-8'><title>locci-proxy architecture</title><style>"
        f"@page {{ size: A4 landscape; margin: 14mm; }} body {{ font-family: {FONT}; color: #0f172a; }}"
        "section { page-break-after: always; } section:last-child { page-break-after: auto; }"
        "h1 { font-size: 22px; } h2 { font-size: 18px; margin: 0 0 8px; }"
        "svg { width: 100%; height: auto; max-height: 150mm; } p { font-size: 12px; color: #475569; }"
        "ol { font-size: 14px; line-height: 1.6; } ol span { color: #475569; }"
        f"</style></head><body><section><h1>locci-proxy {html.escape(version())} architecture</h1>"
        "<p>Diagrams for docs/ARCHITECTURE.md, which explains each one. "
        "Regenerate with python3 docs/diagrams/render.py.</p><ol>"
        + "".join(f"<li><b>{html.escape(t)}</b><br><span>{html.escape(c)}</span></li>" for _, t, c in DIAGRAMS)
        + "</ol></section>" + "".join(pages) + "</body></html>"
    )
    chrome = find_chrome()
    if not chrome:
        sys.exit("SVGs written; Chrome/Chromium not found, so docs/architecture.pdf was not updated (set CHROME)")
    with tempfile.TemporaryDirectory() as tmp:
        page = Path(tmp) / "architecture.html"
        page.write_text(doc)
        out = DOCS / "architecture.pdf"
        subprocess.run([chrome, "--headless", "--disable-gpu", "--no-pdf-header-footer",
                        f"--user-data-dir={tmp}/profile", f"--print-to-pdf={out}", page.as_uri()],
                       check=True, capture_output=True)
    print("wrote docs/architecture.pdf")


if __name__ == "__main__":
    main()
