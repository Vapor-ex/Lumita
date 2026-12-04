"""Lumita's app icon: a frosted glass filmstrip with four liquid-glass frames (pink, matcha,
cyan, gold), the top and bottom frames cut off.

    python assets/icon/gen_icon.py

writes lumita.svg (the icon), lumita-small.svg (simplified for 16-24 px), lumita.ico (all
Windows sizes, PNG-compressed) and lumita-256.png next to this script. Rendering needs the
resvg command line tool (cargo install resvg).
"""

import os
import struct
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))

# (name, luminous centre, colour, deep edge): close to the Windows logo's hues, but Lumita's own.
HUES = [
    ("pink", "#FF7FA0", "#F2477A", "#B81E4E"),
    ("matcha", "#B9E06A", "#8CBF3A", "#567F1A"),
    ("cyan", "#5FE6F7", "#14C3E3", "#0287A8"),
    ("gold", "#FFD86A", "#F2B130", "#B07A0A"),
]

# Icon sizes Windows uses (taskbar, Start, Explorer views, Settings, installer).
SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
SMALL_UP_TO = 24


def liquid(uid, tint=0.86, base_alpha=0.34, cut=0.4, simple=False, edge=0.75):
    """The icon as SVG (256 x 256 units). `tint`: pane opacity; `base_alpha`: film opacity;
    `cut`: how much of the top and bottom frames is cut off; `edge`: thickness shading."""
    S = 256.0
    fw, fh, gap, side = 124.0, 64.0, 10.0, 26.0
    if simple:
        fw, fh, gap, side = 132.0, 70.0, 14.0, 30.0
        tint = max(tint, 0.95)
        base_alpha = max(base_alpha, 0.5)
    vis = 1.0 - cut
    sh = vis * fh * 2 + fh * 2 + gap * 3
    sw = fw + side * 2
    x0, y0 = (S - sw) / 2, (S - sh) / 2
    fx = x0 + side
    rs, rf = (12.0, 8.0) if not simple else (14.0, 9.0)
    rects = []
    ty = y0 + vis * fh - fh
    for _ in range(4):
        rects.append((fx, ty, fw, fh))
        ty += fh + gap

    d = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">',
        "<defs>",
        # Frosted film: milky white, a little denser toward the bottom.
        f'<linearGradient id="base{uid}" x1="0" y1="0" x2="0.3" y2="1">'
        f'<stop offset="0" stop-color="#FFFFFF" stop-opacity="{base_alpha * 0.85:.3f}"/>'
        f'<stop offset="1" stop-color="#E2E9F2" stop-opacity="{min(base_alpha * 1.4, 1):.3f}"/>'
        "</linearGradient>",
        # Rim light: strong on the top-left edges.
        f'<linearGradient id="rim{uid}" x1="0" y1="0" x2="1" y2="1">'
        '<stop offset="0" stop-color="#fff" stop-opacity="0.95"/>'
        '<stop offset="0.45" stop-color="#fff" stop-opacity="0.35"/>'
        '<stop offset="1" stop-color="#fff" stop-opacity="0.6"/></linearGradient>',
        # A faint dark outline, so the glass also reads on white.
        f'<linearGradient id="edge{uid}" x1="0" y1="0" x2="0" y2="1">'
        '<stop offset="0" stop-color="#5A6B80" stop-opacity="0.25"/>'
        '<stop offset="1" stop-color="#2E3A4A" stop-opacity="0.45"/></linearGradient>',
        f'<filter id="sh{uid}" x="-30%" y="-30%" width="160%" height="160%">'
        '<feDropShadow dx="0" dy="5" stdDeviation="6" flood-color="#0B1A33" flood-opacity="0.25"/>'
        "</filter>",
        f'<filter id="soft{uid}" x="-20%" y="-20%" width="140%" height="140%">'
        '<feGaussianBlur stdDeviation="3.4"/></filter>',
        f'<filter id="cast{uid}" x="-30%" y="-30%" width="160%" height="160%">'
        '<feGaussianBlur stdDeviation="4.5"/></filter>',
    ]
    for name, light, mid, deep in HUES:
        # Luminous in the middle, the full colour toward the edges.
        d.append(
            f'<radialGradient id="g{name}{uid}" cx="0.5" cy="0.42" r="0.7">'
            f'<stop offset="0" stop-color="{light}" stop-opacity="{tint:.3f}"/>'
            f'<stop offset="0.75" stop-color="{mid}" stop-opacity="{tint:.3f}"/>'
            f'<stop offset="1" stop-color="{mid}" stop-opacity="{tint:.3f}"/></radialGradient>'
        )
        # Fine rim: light along the top edge, the luminous colour along the bottom.
        d.append(
            f'<linearGradient id="r{name}{uid}" x1="0" y1="0" x2="0" y2="1">'
            '<stop offset="0" stop-color="#fff" stop-opacity="0.7"/>'
            '<stop offset="0.3" stop-color="#fff" stop-opacity="0"/>'
            f'<stop offset="0.8" stop-color="{light}" stop-opacity="0"/>'
            f'<stop offset="1" stop-color="{light}" stop-opacity="0.6"/></linearGradient>'
        )
    # The strip, with its perforations cut out.
    d.append(f'<mask id="m{uid}" maskUnits="userSpaceOnUse" x="0" y="0" width="256" height="256">')
    d.append(f'<rect x="{x0}" y="{y0}" width="{sw}" height="{sh}" rx="{rs}" fill="#fff"/>')
    hw, hh, pitch = (13.0, 10.0, 21.0) if not simple else (14.0, 12.0, 30.0)
    hl = x0 + (side - hw) / 2
    hr = x0 + sw - side + (side - hw) / 2
    n = int((sh - 8) // pitch)
    start = y0 + (sh - (n - 1) * pitch - hh) / 2
    holes = []
    for k in range(n):
        hy = start + k * pitch
        for hx in (hl, hr):
            holes.append((hx, hy))
            d.append(
                f'<rect x="{hx:.2f}" y="{hy:.2f}" width="{hw}" height="{hh}" rx="3" fill="#000"/>'
            )
    d.append("</mask>")
    d.append(
        f'<clipPath id="c{uid}"><rect x="{x0}" y="{y0}" width="{sw}" height="{sh}" rx="{rs}"/>'
        "</clipPath>"
    )
    for k, (x, y, w, h) in enumerate(rects):
        d.append(
            f'<clipPath id="p{k}{uid}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rf}"/>'
            "</clipPath>"
        )
    d.append("</defs>")

    d.append(f'<g filter="url(#sh{uid})"><g mask="url(#m{uid})">')
    d.append(f'<rect x="{x0}" y="{y0}" width="{sw}" height="{sh}" fill="url(#base{uid})"/>')
    d.append(f'<g clip-path="url(#c{uid})">')
    for k, ((name, light, mid, deep), (x, y, w, h)) in enumerate(zip(HUES, rects)):
        if not simple:
            # The pane's own coloured shadow on the film below it.
            d.append(
                f'<rect x="{x + 3}" y="{y + 5}" width="{w - 6}" height="{h - 2}" rx="{rf}" '
                f'fill="{mid}" opacity="0.40" filter="url(#cast{uid})"/>'
            )
        d.append(
            f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rf}" fill="url(#g{name}{uid})"/>'
        )
        if not simple:
            # Thickness: the colour deepens just inside every edge, most along the bottom.
            d.append(f'<g clip-path="url(#p{k}{uid})" filter="url(#soft{uid})">')
            d.append(
                f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rf}" fill="none" '
                f'stroke="{deep}" stroke-width="9" stroke-opacity="{edge:.2f}"/>'
            )
            d.append(
                f'<rect x="{x}" y="{y + h - 8}" width="{w}" height="12" fill="{deep}" '
                f'opacity="{edge * 0.45:.2f}"/>'
            )
            d.append("</g>")
        d.append(
            f'<rect x="{x + 0.6}" y="{y + 0.6}" width="{w - 1.2}" height="{h - 1.2}" '
            f'rx="{rf - 0.6}" fill="none" stroke="url(#r{name}{uid})" stroke-width="1.2"/>'
        )
    d.append("</g></g>")
    if not simple:
        # Light catching the cut edges of the perforations.
        for hx, hy in holes:
            d.append(
                f'<rect x="{hx:.2f}" y="{hy:.2f}" width="{hw}" height="{hh}" rx="3" fill="none" '
                'stroke="#fff" stroke-opacity="0.55" stroke-width="1"/>'
            )
    d.append(
        f'<rect x="{x0 + 0.5}" y="{y0 + 0.5}" width="{sw - 1}" height="{sh - 1}" '
        f'rx="{rs - 0.5}" fill="none" stroke="url(#edge{uid})" stroke-width="1"/>'
    )
    d.append(
        f'<rect x="{x0 + 1.5}" y="{y0 + 1.5}" width="{sw - 3}" height="{sh - 3}" '
        f'rx="{rs - 1.5}" fill="none" stroke="url(#rim{uid})" stroke-width="1.5"/>'
    )
    d.append("</g></svg>")
    return "\n".join(d)


def render(svg, px, out):
    subprocess.run(["resvg", "-w", str(px), "-h", str(px), svg, out], check=True)


def write_ico(pngs, path):
    """An .ico with one PNG-compressed image per size (supported since Windows Vista)."""
    header = struct.pack("<HHH", 0, 1, len(pngs))
    offset = 6 + 16 * len(pngs)
    entries, data = b"", b""
    for px, png in pngs:
        dim = 0 if px >= 256 else px  # 0 means 256
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png), offset + len(data))
        data += png
    with open(path, "wb") as f:
        f.write(header + entries + data)


def main():
    big = os.path.join(HERE, "lumita.svg")
    small = os.path.join(HERE, "lumita-small.svg")
    with open(big, "w", encoding="utf-8", newline="\n") as f:
        f.write(liquid("l") + "\n")
    with open(small, "w", encoding="utf-8", newline="\n") as f:
        f.write(liquid("s", simple=True) + "\n")
    pngs = []
    with tempfile.TemporaryDirectory() as tmp:
        for px in SIZES:
            out = os.path.join(tmp, f"{px}.png")
            render(small if px <= SMALL_UP_TO else big, px, out)
            with open(out, "rb") as f:
                pngs.append((px, f.read()))
    write_ico(pngs, os.path.join(HERE, "lumita.ico"))
    render(big, 256, os.path.join(HERE, "lumita-256.png"))
    print("wrote lumita.svg, lumita-small.svg, lumita.ico, lumita-256.png")


if __name__ == "__main__":
    main()
