"""Generates banner-dark.svg and banner-light.svg: compact Barents mark and wordmark.

Usage: python3 docs/assets/banner.py
"""

from pathlib import Path

W, H = 520, 108
SUBLINE = "Systematic trading on NautilusTrader, in Rust"
SANS = "ui-sans-serif, system-ui, -apple-system, 'Segoe UI', Inter, Helvetica, Arial, sans-serif"
MONO = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"


def build_svg(*, dark: bool) -> str:
    fg = "#f0f6fc" if dark else "#1f2328"
    muted = "#8b949e" if dark else "#656d76"
    accent = "#58a6ff" if dark else "#0969da"
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}" role="img" aria-label="Barents">
  <title>Barents</title>
  <g transform="translate(8, 18)">
    <polygon points="34,4 64,46 46,46 34,29 22,46 4,46" fill="{fg}"/>
    <polygon points="10,56 58,56 48,70 20,70" fill="{accent}"/>
  </g>
  <text x="96" y="70" font-family="{SANS}" font-size="62" font-weight="600" letter-spacing="-1.8" fill="{fg}">Barents</text>
  <text x="98" y="98" font-family="{MONO}" font-size="13.5" fill="{muted}" letter-spacing="0.1">{SUBLINE}</text>
</svg>
'''


def main() -> None:
    out_dir = Path("docs/assets")
    (out_dir / "banner-dark.svg").write_text(build_svg(dark=True), encoding="utf-8")
    (out_dir / "banner-light.svg").write_text(build_svg(dark=False), encoding="utf-8")


if __name__ == "__main__":
    main()
