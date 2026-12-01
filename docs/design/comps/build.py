"""Build the static Kinora design comps and optionally capture them in Edge."""

import argparse
from contextlib import contextmanager
from html import escape
from pathlib import Path
import shutil
import struct
import subprocess
import tomllib
from uuid import uuid4


COMPS = Path(__file__).resolve().parent
DESIGN = COMPS.parent
ICONS = DESIGN / "icons"
FONT_LINK = "https://fonts.googleapis.com/css2?family=Manrope:wght@400..800&display=swap"
EDGE = Path("C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe")
THEMES = {path.stem: tomllib.loads(path.read_text(encoding="utf-8"))
          for path in sorted((DESIGN / "themes").glob("*.toml"))}
LOGO = (DESIGN / "assets" / "logo.svg").read_text(encoding="utf-8").strip()


def svg(name, extra=""):
    source = (ICONS / f"{name}.svg").read_text(encoding="utf-8").strip()
    return source.replace("<svg ", f'<svg class="icon {extra}" aria-hidden="true" ', 1)


def logo():
    return LOGO.replace("<svg ", '<svg class="logo" aria-hidden="true" ', 1)


def button(icon, label, classes="", text=False, **attributes):
    label = escape(label, quote=True)
    attrs = "".join(f' {key.replace("_", "-")}="{escape(value, quote=True)}"'
                    for key, value in attributes.items())
    style = "text-button" if text else "icon-button"
    content = svg(icon) + (f"<span>{label}</span>" if text else "")
    return f'<button type="button" class="{style} {classes}" aria-label="{label}" title="{label}"{attrs}>{content}</button>'


def window(title, *, chapter=False, overlay=False, extra="", close_only=False):
    title_details = '<span class="muted chapter">·&nbsp; Low Tide</span>' if chapter else ""
    regular = "" if close_only else (
        button("pin", "Always on top", aria_pressed="false")
        + button("minimize", "Minimize")
        + button("maximize", "Maximize")
    )
    shape = "window-overlay" if overlay else ""
    return f"""
    <header class="window {shape}">
      <div class="window-label">{logo()}<span>{title}</span>{title_details}</div>
      <div class="window-actions">{extra}{regular}{button("close", "Close window")}</div>
    </header>"""


def seek(pip=False):
    segments = [(21, 100, 100), (25, 41.6, 100), (29, 0, 21), (25, 0, 0)]
    pieces = "".join(f'<span class="seek-segment" style="--length:{size};--played:{played}%;--buffered:{buffered}%"></span>'
                     for size, played, buffered in segments)
    preview = "" if pip else """
      <span class="seek-preview" aria-hidden="true">
        <span class="film"></span><span>02:14 · Low Tide</span>
      </span>"""
    return f"""
    <div class="seek" tabindex="0" role="slider" aria-label="Seek" aria-valuemin="0"
         aria-valuenow="134" aria-valuemax="428" aria-valuetext="2 minutes 14 seconds of 7 minutes 8 seconds"
         style="--progress:31.3%">
      <span class="seek-segments" aria-hidden="true">{pieces}</span>
      <span class="seek-knob" aria-hidden="true"></span>{preview}
    </div>"""


def controls(*, overlay=False, menu=False, panel=""):
    transport = (
        button("prev", "Previous item", "optional")
        + button("pause", "Pause")
        + button("next", "Next item", "optional")
        + button("volume-2", "Mute", aria_pressed="false")
    )
    actions = (
        button("subtitles", "Subtitles", "optional")
        + button("playlist", "Playlist", "optional active" if panel == "playlist" else "optional",
                 aria_expanded=str(panel == "playlist").lower())
        + button("together", "Watch Together", "optional active" if panel == "together" else "optional",
                 aria_expanded=str(panel == "together").lower())
        + button("settings", "Playback settings", "is-open" if menu else "", aria_expanded=str(menu).lower())
        + button("pip", "Picture in Picture", "optional")
        + button("fullscreen", "Full screen")
    )
    return f"""
    <div class="controls {'overlay' if overlay else 'docked'}" aria-label="Playback controls">
      {seek()}
      <div class="row">
        <div class="player-actions">{transport}
          <span class="timecode"><strong>02:14</strong><span class="muted"> / 07:08</span></span>
        </div>
        <div class="player-actions">{actions}</div>
      </div>
    </div>"""


def playback_menu():
    options = [
        ("speed", "Playback speed", "1.25×"),
        ("subtitles", "Subtitles", "English (SDH)"),
        ("audio-track", "Audio track", "English · 5.1"),
        ("chapters", "Chapters", "Low Tide"),
    ]
    rows = "".join(
        f'<button type="button" class="menu-row">{svg(icon)}<span>{label}</span>'
        f'<span class="value">{value}</span>{svg("chevron-right", "chevron")}</button>'
        for icon, label, value in options
    )
    return f'<div class="playback-menu" role="group" aria-label="Playback settings">{rows}</div>'


def cinema(*, fit=False, menu=False, panel=""):
    mode = " film-fit" if fit else " film-fill"
    return f"""
    <section class="media cinema {'fit-media' if fit else ''}" aria-label="Afterimage video player">
      <div class="film{mode}" aria-hidden="true"></div>
      {window("Afterimage", chapter=True, overlay=True)}
      {controls(overlay=True, menu=menu, panel=panel)}
      {playback_menu() if menu else ""}
    </section>"""


def thumb(kind):
    return f'<span class="thumb {kind}" aria-hidden="true"></span>'


def home():
    rows = [
        ("film", "Afterimage.mkv", "Resume · 02:14"),
        ("photo-art", "Basalt Study 03.jpg", "Photo"),
        ("film still-cool", "Blue Hour.mp4", "Resume · 04:28"),
    ]
    items = "".join(
        f'<li><button type="button" class="recent-row">{thumb(kind)}'
        f'<span>{name}</span><span class="muted">{value}</span>{svg("chevron-right", "muted")}</button></li>'
        for kind, name, value in rows
    )
    return f"""
    <main class="home">
      {window("Kinora", extra=button("settings", "Settings"))}
      <div class="home-body">
        <section class="home-intro">
          {logo()}
          <h1>Kinora</h1>
          <p class="muted">Drop a media file here</p>
          {button("folder-open", "Open file", "home-primary", text=True)}
          <div class="home-secondary">
            {button("link", "Open URL", text=True)}
            {button("together", "Join a room", text=True)}
          </div>
        </section>
        <section class="recent" aria-labelledby="recent-heading">
          <div class="recent-header"><h2 id="recent-heading">Recent media</h2><button type="button">Clear history</button></div>
          <ul class="recent-list">{items}</ul>
        </section>
      </div>
    </main>"""


def classic():
    films = [
        ("film", "Afterimage", "07:08", "Now playing"),
        ("film still-cool", "Blue Hour", "09:42", ""),
        ("photo-art still-warm", "Sediment", "04:36", ""),
        ("film still-edge", "Soft Return", "11:20", ""),
    ]
    entries = "".join(
        f'<li><button type="button" class="queue-row" {"aria-current=true" if status else ""}>'
        f'{thumb(kind)}<span class="queue-file"><strong>{name}</strong>'
        + (f'<small class="muted">{status}</small>' if status else "")
        + f'</span><small class="muted">{duration}</small></button></li>'
        for kind, name, duration, status in films
    )
    return f"""
    <main class="shell classic">
      {window("Afterimage")}
      <div class="two-up">
        <div class="classic-left">
          <div class="media fit-media" aria-label="Afterimage video"><div class="film film-fit"></div></div>
          {controls(panel="playlist")}
        </div>
        <aside class="panel" aria-labelledby="queue-heading">
          <div class="queue-header">
            <div class="panel-heading">
              <h1 id="queue-heading">Playlist</h1>
              <div class="window-actions">
                {button("plus", "Add files")}{button("close", "Close playlist")}
              </div>
            </div>
            <p class="muted">4 items · 32:46</p>
          </div>
          <ol class="queue">{entries}</ol>
        </aside>
      </div>
    </main>"""


def mini():
    return f"""
    <main class="desktop" aria-label="Desktop">
      <section class="pip-window media" aria-label="Picture in Picture hover state">
        <div class="film film-fill" aria-hidden="true"></div>
        <div class="window-actions pip-top">
          {button("exit-pip", "Back to full player")}
          {button("pinned", "Always on top", "active", aria_pressed="true")}
          {button("close", "Close Picture in Picture")}
        </div>
        <div class="pip-center" aria-label="Transport">
          {button("skip-back-10", "Back 10 seconds")}
          {button("pause", "Pause")}
          {button("skip-fwd-10", "Forward 10 seconds")}
        </div>
        <div class="pip-bottom">{seek(pip=True)}</div>
      </section>
    </main>"""


def together():
    messages = [
        ("JR", "Jules", "21:04", "Ready when you are."),
        ("RN", "You", "21:05", "Starting from Low Tide."),
        ("JR", "Jules", "21:06", "Perfect, I’m synced."),
    ]
    chat = "".join(
        f'<li class="message"><div class="message-meta"><span class="initials" aria-hidden="true">{initials}</span>'
        f'<span>{name}</span><time>{time}</time></div><p>{message}</p></li>'
        for initials, name, time, message in messages
    )
    return f"""
    <main class="two-up together">
      {cinema(fit=True, panel="together")}
      <aside class="panel room-panel" aria-labelledby="room-heading">
        <div class="panel-heading"><h1 id="room-heading">Watch Together</h1>{button("close", "Close room panel")}</div>
        <p class="room-status muted">In sync · Direct connection</p>
        {button("copy", "Copy invite", "room-invite", text=True)}
        <section class="room-section" aria-labelledby="people-heading">
          <h2 id="people-heading">In this room</h2>
          <ul class="members">
            <li class="member"><span class="initials" aria-hidden="true">RN</span><span>You</span><span class="muted">Host</span></li>
            <li class="member"><span class="initials" aria-hidden="true">JR</span><span>Jules</span><span class="muted">Guest</span></li>
          </ul>
        </section>
        <section class="room-section chat" aria-labelledby="chat-heading">
          <h2 id="chat-heading">Chat</h2>
          <ul class="messages">{chat}</ul>
          <div class="composer">
            <input type="text" aria-label="Message" placeholder="Write a message">
            {button("emoji", "Add reaction")}{button("send", "Send message")}
          </div>
        </section>
        <button type="button" class="text-button end-room">End session</button>
      </aside>
    </main>"""


def photo():
    photos = ["still-edge", "still-warm", "", "still-close", "still-blue", "still-gold"]
    thumbnails = "".join(
        f'<button type="button" aria-label="Basalt Study {index:02}" {"aria-current=true" if index == 3 else ""}>'
        f'{thumb(f"photo-art {kind}")}</button>'
        for index, kind in enumerate(photos, 1)
    )
    tools = (
        button("zoom-out", "Zoom out")
        + '<span class="zoom-readout">Fit · 17%</span>'
        + button("zoom-in", "Zoom in")
        + button("info", "EXIF", "is-open", text=True, aria_expanded="true")
    )
    return f"""
    <main class="shell photo">
      {window("Basalt Study 03", extra=tools)}
      <div class="two-up photo-body">
        <figure class="media photo-view">
          <div class="photo-art" role="img" aria-label="Abstract dark ridge above copper-colored dunes"></div>
          {button("prev-photo", "Previous photo", "photo-arrow prev")}
          {button("next-photo", "Next photo", "photo-arrow next")}
        </figure>
        <aside class="panel" aria-labelledby="photo-heading">
          <div class="panel-heading"><h1 id="photo-heading">EXIF</h1>{button("chevron-right", "Collapse EXIF")}</div>
          <p class="photo-caption">Basalt Study 03.jpg</p>
          <dl class="photo-details">
            <dt>Dimensions</dt><dd>6000 × 4000</dd>
            <dt>Focal length</dt><dd>50 mm</dd>
            <dt>Aperture</dt><dd>f/8</dd>
            <dt>Shutter</dt><dd>1/250 s</dd>
            <dt>ISO</dt><dd>100</dd>
          </dl>
        </aside>
      </div>
      <nav class="filmstrip" aria-label="Photos in folder">{thumbnails}</nav>
    </main>"""


def settings():
    categories = [("appearance", "Appearance"), ("play", "Playback"), ("subtitles", "Subtitles"),
                  ("together", "Watch Together"), ("privacy", "Privacy")]
    nav = "".join(f'<button type="button" class="nav-item" {"aria-current=page" if index == 0 else ""}>'
                  f'{svg(icon)}<span>{label}</span></button>'
                  for index, (icon, label) in enumerate(categories))
    swatches = "".join(
        f'<button type="button" class="choice" role="radio" aria-checked="{str(key == "midnight").lower()}">'
        f'<span class="swatch theme-{key}" aria-hidden="true"></span>'
        f'<span class="name">{THEMES[key]["meta"]["name"]}</span></button>'
        for key in ("midnight", "oled", "daylight", "ember")
    )
    sketches = {
        "Cinema": '<span class="film"></span><span class="rail"></span>',
        "Classic": '<span class="film classic-frame"></span><span class="rail classic-rail"></span><span class="classic-side"></span>',
        "Mini": '<span class="film mini-frame"></span>',
    }
    layouts = "".join(
        f'<button type="button" class="choice" role="radio" aria-checked="{str(label == "Cinema").lower()}">'
        f'<span class="layout-example" aria-hidden="true"><span class="layout-diagram">{drawing}</span></span>'
        f'<span class="name">{label}</span></button>'
        for label, drawing in sketches.items()
    )
    return f"""
    <main class="shell settings">
      {window("Settings", close_only=True)}
      <div class="settings-body">
        <nav class="settings-nav" aria-label="Settings categories">{nav}</nav>
        <section aria-labelledby="appearance-heading">
          <h1 id="appearance-heading">Appearance</h1>
          <div class="settings-section">
            <h2 id="theme-heading">Theme</h2>
            <div class="choice-grid" style="--columns:4" role="radiogroup" aria-labelledby="theme-heading">{swatches}</div>
          </div>
          <div class="settings-section">
            <h2 id="layout-heading">Layout</h2>
            <div class="choice-grid" style="--columns:3" role="radiogroup" aria-labelledby="layout-heading">{layouts}</div>
          </div>
          <div class="setting-row">
            <span id="motion-label">Reduced motion</span>
            <button type="button" class="text-button" aria-labelledby="motion-label motion-value" aria-expanded="false">
              <span id="motion-value">Follow system</span>{svg("chevron-down")}
            </button>
          </div>
        </section>
      </div>
    </main>"""


def theme_css():
    lines = ["/* Generated by build.py from ../themes/*.toml. */"]
    for key, theme in THEMES.items():
        lines.append(f".theme-{key} {{")
        for section in ("color", "shape", "typography", "motion"):
            for identifier, value in theme[section].items():
                if identifier == "font_family":
                    value = f'"{value}"'
                elif section in ("shape", "typography"):
                    value = f"{value}px"
                elif section == "motion":
                    value = f"{value}ms"
                lines.append(f"  --{identifier.replace('_', '-')}: {value};")
        lines.append("}")
    return "\n".join(lines) + "\n"


def page(title, name, body, *, styles=""):
    prefix = "../comps/" if name == "icons" else ""
    theme = name if name in THEMES else "midnight"
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{title} · Kinora</title>
  <link rel="stylesheet" href="{FONT_LINK.replace('&', '&amp;')}">
  <link rel="stylesheet" href="{prefix}themes.css">
  <link rel="stylesheet" href="{prefix}comp.css">
  {styles}
</head>
<body class="theme-{theme}">
{body.strip()}
</body>
</html>
"""


def icon_preview():
    groups = {
        "Transport and sound": "play pause prev next skip-back-10 skip-fwd-10 volume-0 volume-1 volume-2 mute subtitles audio-track settings speed",
        "Player and window": "pip exit-pip fullscreen exit-fullscreen pin pinned playlist chapters close minimize maximize restore",
        "Rooms and files": "together link copy chat emoji send folder-open url search plus film",
        "Photos and navigation": "zoom-in zoom-out fit rotate info prev-photo next-photo slideshow check chevron-down chevron-right appearance privacy more",
    }
    light = "theme-daylight"
    markup = []
    covered = []
    for title, names in groups.items():
        covered.extend(names.split())
        items = "".join(
            f'<li><div class="samples">{svg(name)}<span class="{light}">{svg(name)}</span>{svg(name, "master")}</div>'
            f'<a href="{name}.svg">{name}</a></li>'
            for name in names.split()
        )
        markup.append(f'<section><h2>{title}</h2><ul>{items}</ul></section>')
    assert sorted(covered) == sorted(path.stem for path in ICONS.glob("*.svg"))
    styles = """<style>
      main { height: auto; max-width: 1120px; margin: 0 auto; padding: 48px 32px; }
      header { display: flex; gap: 12px; align-items: center; }
      p { margin-top: 8px; }
      section { margin-top: 40px; }
      ul { display: grid; grid-template-columns: repeat(auto-fit, minmax(130px, 1fr)); gap: 12px; margin-top: 12px; }
      li { min-width: 0; background: var(--surface); padding: 10px 12px; border-radius: var(--radius-sm); }
      .samples { display: flex; align-items: center; justify-content: space-between; gap: 4px; }
      .samples span { display: inline-grid; place-items: center; width: 30px; height: 30px; background: var(--background); color: var(--text); }
      .samples .master { width: 24px; height: 24px; color: var(--text-muted); }
      a { display: block; margin-top: 8px; color: var(--text); font-size: var(--size-xs); overflow-wrap: anywhere; }
    </style>"""
    body = (f"<main><header>{logo()}<h1>Kinora Line</h1></header>"
            '<p class="muted">20 px on Midnight and Daylight, then 24 px at the master size.</p>'
            + "".join(markup) + "</main>")
    return page("Kinora Line", "icons", body, styles=styles)


def comp_sources():
    screens = {
        "home": page("Home", "midnight", home()),
        "classic": page("Classic", "midnight", classic()),
        "mini-pip": page("Picture in Picture", "midnight", mini()),
        "together": page("Watch Together", "midnight", together()),
        "photo": page("Photo viewer", "midnight", photo()),
        "settings": page("Appearance", "midnight", settings()),
    }
    for theme in ("midnight", "daylight", "oled"):
        key = "cinema" if theme == "midnight" else f"cinema-{theme}"
        screens[key] = page(f'Cinema · {THEMES[theme]["meta"]["name"]}', theme,
                            f'<main class="cinema-page">{cinema(menu=True)}</main>')
    return screens


def build(screens, names):
    (COMPS / "themes.css").write_text(theme_css(), encoding="utf-8", newline="\n")
    if len(names) == len(screens):
        (ICONS / "SPRITE.html").write_text(icon_preview(), encoding="utf-8", newline="\n")
    for name in names:
        (COMPS / f"{name}.html").write_text(screens[name], encoding="utf-8", newline="\n")


@contextmanager
def edge_profile():
    profile = COMPS / f".edge-{uuid4().hex}"
    profile.mkdir()
    try:
        yield profile
    finally:
        if profile.resolve().parent != COMPS:
            raise RuntimeError(f"Unexpected Edge profile path: {profile}")
        shutil.rmtree(profile)


def render(names, edge):
    for name in names:
        png = COMPS / f"{name}.png"
        with edge_profile() as profile:
            pending = profile / png.name
            result = subprocess.run([
                str(edge), "--headless=new", "--disable-gpu", "--hide-scrollbars",
                "--window-size=1440,900", "--force-device-scale-factor=1",
                "--virtual-time-budget=6000", "--no-first-run", f"--user-data-dir={profile}",
                f"--screenshot={pending}", (COMPS / f"{name}.html").as_uri(),
            ], capture_output=True, timeout=45)
            if result.returncode:
                raise RuntimeError(f"Edge failed for {name}: {result.stderr.decode(errors='replace')}")
            with pending.open("rb") as image:
                header = image.read(24)
            if header[:8] != b"\x89PNG\r\n\x1a\n" or struct.unpack(">II", header[16:24]) != (1440, 900):
                raise RuntimeError(f"Unexpected screenshot dimensions for {png}")
            pending.replace(png)
        print(f"{png.name}: 1440 × 900")


if __name__ == "__main__":
    screens = comp_sources()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--render", action="store_true", help="capture each HTML comp in headless Edge")
    parser.add_argument("--edge", type=Path, default=EDGE, help="path to the Edge executable")
    parser.add_argument("--only", nargs="+", choices=screens, metavar="COMP",
                        help=f"build only the named comps ({', '.join(screens)})")
    args = parser.parse_args()
    names = dict.fromkeys(args.only or screens)
    build(screens, names)
    if args.render:
        render(names, args.edge)
