# Kinora poster and social preview

Run both commands from the repository root. The pages use the local Manrope font and app screenshots.

```sh
~/.cache/ms-playwright/chromium_headless_shell-1255/chrome-linux/headless_shell --headless --hide-scrollbars \
  --window-size=3200,1800 --screenshot=docs/poster/kinora-poster.png docs/poster/poster.html

~/.cache/ms-playwright/chromium_headless_shell-1255/chrome-linux/headless_shell --headless --hide-scrollbars \
  --window-size=1280,640 --screenshot=docs/poster/kinora-social.png docs/poster/social.html
```

Some Playwright installs place the binary at `chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell` under the same cache directory. Use the path in your install.

See [screenshot credits](../../website/features/index.html#credits) for the trailer sources and licence.
