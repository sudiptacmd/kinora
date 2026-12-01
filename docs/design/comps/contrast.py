"""Check and print the encoded-sRGB contrast ratios used in DESIGN.md."""

from itertools import product
from pathlib import Path
import tomllib


def rgb(hex_color):
    return bytes.fromhex(hex_color.removeprefix("#"))


def composite(color, frame):
    *channels, alpha = color
    return tuple(round((channel * alpha + frame * (255 - alpha)) / 255)
                 for channel in channels)


def luminance(color):
    channels = (channel / 255 for channel in color)
    linear = (v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in channels)
    return sum(channel * weight for channel, weight in zip(linear, (0.2126, 0.7152, 0.0722)))


def contrast(foreground, background):
    low, high = sorted(map(luminance, (foreground, background)))
    return (high + 0.05) / (low + 0.05)


def require(ratio, minimum, label):
    if ratio < minimum:
        raise ValueError(f"{label}: {ratio:.2f}:1 is below {minimum}:1")
    return ratio


def verify(path):
    palette = {key: rgb(value) for key, value in tomllib.loads(path.read_text())["color"].items()}
    for key in ("scrim_top", "scrim_bottom", "overlay"):
        ratios = []
        for frame in (0, 255):
            backing = composite(palette[key], frame)
            for foreground in ("text", "text_muted", "accent"):
                ratio = require(contrast(palette[foreground], backing), 4.5,
                                f"{path.stem} {key} {foreground} on frame {frame}")
                if foreground != "accent":
                    ratios.append(ratio)
            if key != "scrim_top":
                for rail in ("seek_track", "seek_buffer", "seek_fill"):
                    require(contrast(palette[rail], backing), 3, f"{path.stem} {key} {rail} on frame {frame}")
        print(f"| {path.stem} | `{key}` | {ratios[0]:.2f} / {ratios[1]:.2f} | {ratios[2]:.2f} / {ratios[3]:.2f} |")

    surfaces = ("background", "surface", "surface_alt")
    text_colors = ("text", "text_muted", "accent", "danger", "success")
    for foreground, background in product(text_colors, surfaces):
        require(contrast(palette[foreground], palette[background]), 4.5,
                f"{path.stem} {foreground} on {background}")
    require(contrast(palette["accent_text"], palette["accent"]), 4.5, f"{path.stem} Home CTA")
    require(contrast(palette["focus"], palette["background"]), 3, f"{path.stem} focus ring")


if __name__ == "__main__":
    for theme in sorted((Path(__file__).resolve().parent.parent / "themes").glob("*.toml")):
        verify(theme)
