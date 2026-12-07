(() => {
  const menu = document.querySelector('.mobile-menu');
  menu?.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || !menu.open) return;
    menu.open = false;
    menu.querySelector('summary').focus();
  });

  const download = document.querySelector('[data-download]');
  if (!download) return;

  const downloadPage = new URL('../../download/', document.currentScript.src);
  const onDownloadPage = Boolean(document.getElementById('platforms'));
  const api = 'https://api.github.com/repos/sudiptacmd/kinora/releases?per_page=10';
  const releaseBase = 'https://github.com/sudiptacmd/kinora/releases/';
  const cacheKey = 'kinora.release.v4';
  const formats = {
    'msi-x64': /-windows-x64\.msi$/i,
    'zip-x64': /-windows-x64\.zip$/i,
    'msi-arm64': /-windows-arm64\.msi$/i,
    'zip-arm64': /-windows-arm64\.zip$/i,
    'dmg-universal': /-macos-universal\.dmg$/i,
    'apk-arm64': /-android-arm64\.apk$/i,
    'appimage-x64': /-linux-x86_64\.AppImage$/i,
    'targz-x64': /-linux-x86_64\.tar\.gz$/i,
    'deb-x64': /-linux-x86_64\.deb$/i,
    'rpm-x64': /-linux-x86_64\.rpm$/i,
    'appimage-arm64': /-linux-aarch64\.AppImage$/i,
    'targz-arm64': /-linux-aarch64\.tar\.gz$/i,
    'deb-arm64': /-linux-aarch64\.deb$/i,
    'rpm-arm64': /-linux-aarch64\.rpm$/i,
    'apk-arm64': /-android-arm64\.apk$/i,
    sums: /^SHA256SUMS$/,
  };
  const platforms = {
    windows: { name: 'Windows', package: 'msi', detail: 'MSI', arch: { x64: 'x64', arm64: 'ARM64' } },
    macos: { name: 'macOS', package: 'dmg', detail: 'DMG', arch: { universal: 'Universal' } },
    linux: { name: 'Linux', package: 'appimage', detail: 'AppImage', arch: { x64: 'x86_64', arm64: 'aarch64' } },
    android: { name: 'Android', package: 'apk', detail: 'APK', arch: { arm64: 'arm64' } },
  };

  function detectPlatform() {
    const hints = navigator.userAgentData;
    const ua = navigator.userAgent;
    const platform = hints?.platform || navigator.platform || '';
    const signature = platform + ' ' + ua;
    const chromeOS = /CrOS|Chrome OS/i.test(signature);
    let os;
    if (/Android/i.test(ua)) {
      os = 'android';
    } else if (hints?.mobile || /iPhone|iPad|iPod|\biOS\b/i.test(signature)
        || (/Mac/i.test(platform) && navigator.maxTouchPoints > 1)) {
      os = 'mobile';
    } else if (/Win/i.test(platform) || /Windows/i.test(ua)) {
      os = 'windows';
    } else if (/Mac/i.test(signature)) {
      os = 'macos';
    } else if (chromeOS || /Linux/i.test(signature)) {
      os = 'linux';
    }
    let architecture = 'x64';
    if (/aarch64|arm64/i.test(signature)) {
      architecture = 'arm64';
    } else if (/armv\d/i.test(signature)) {
      architecture = 'arm-32';
    }
    // The Android build is arm64 only; its user agent rarely says so (and 32-bit userlands report armv8l).
    if (os === 'android') architecture = 'arm64';
    return { os, chromeOS, architecture };
  }

  async function detectArchitecture(device) {
    const hints = navigator.userAgentData;
    if (!platforms[device.os] || !hints?.getHighEntropyValues) return device;

    try {
      const hintsResult = await Promise.race([
        hints.getHighEntropyValues(['architecture', 'bitness']),
        new Promise((resolve) => setTimeout(resolve, 750)),
      ]);
      if (hintsResult?.architecture === 'arm') device.architecture = 'arm64';
      if (hintsResult?.architecture === 'x86') {
        device.architecture = hintsResult.bitness === '32' && !/Win64|WOW64/i.test(navigator.userAgent)
          ? 'x86-32'
          : 'x64';
      }
    } catch {
      // The user agent may decline to share architecture.
    }
    return device;
  }

  function cachedRelease() {
    try {
      const entry = JSON.parse(sessionStorage.getItem(cacheKey));
      return entry?.expires > Date.now() ? entry.release : undefined;
    } catch {
      return undefined;
    }
  }

  function cacheRelease(release) {
    try {
      const expires = Date.now() + (release ? 3600000 : 300000);
      sessionStorage.setItem(cacheKey, JSON.stringify({ expires, release }));
    } catch {
      // Downloads also work with browser storage disabled.
    }
  }

  async function fetchRelease() {
    const cached = cachedRelease();
    if (cached !== undefined) return cached;

    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 4000);
    try {
      const response = await fetch(api, {
        headers: { Accept: 'application/vnd.github+json' },
        signal: controller.signal,
        credentials: 'omit',
      });
      if (response.status === 404) {
        cacheRelease(null);
        return null;
      }
      if (!response.ok) return undefined;

      const releases = await response.json();
      if (!Array.isArray(releases)) return undefined;

      // GitHub returns newest first. A public stable release takes precedence.
      const published = releases.filter((release) => release && !release.draft && release.tag_name);
      const latest = published.find((release) => !release.prerelease) || published[0];
      if (!latest) {
        cacheRelease(null);
        return null;
      }

      // Android may be released on its own version, so a package missing from the latest release is taken from
      // the newest release that has it.
      const searched = [latest, ...published.filter((release) => release !== latest)];
      const assets = {};
      for (const [name, pattern] of Object.entries(formats)) {
        for (const candidate of searched) {
          const files = Array.isArray(candidate.assets) ? candidate.assets : [];
          const asset = files.find((file) => file && pattern.test(file.name)
            && file.browser_download_url?.startsWith(releaseBase + 'download/'));
          if (asset) {
            assets[name] = asset.browser_download_url;
            break;
          }
          if (name === 'sums') break;
        }
      }

      const release = { tag: latest.tag_name, prerelease: latest.prerelease, assets };
      cacheRelease(release);
      return release;
    } catch {
      return undefined;
    } finally {
      clearTimeout(timeout);
    }
  }

  function anchor(id) {
    return onDownloadPage ? '#' + id : new URL('#' + id, downloadPage).href;
  }

  function setButton(label, href, detail = '') {
    download.href = href;
    download.querySelector('[data-download-label]').textContent = label;
    const detailNode = download.querySelector('[data-download-detail]');
    detailNode.textContent = detail;
    detailNode.hidden = !detail;
  }

  function update(device, release) {
    const { os, architecture, chromeOS } = device;
    let message = '';
    let unsupported = false;

    if (os === 'mobile') {
      message = 'Kinora runs on desktop and Android. An iOS app is planned.';
      setButton('Get Kinora for desktop', onDownloadPage ? '#platforms' : downloadPage.href);
    } else if (platforms[os]) {
      const platform = platforms[os];
      if (os !== 'macos' && architecture.endsWith('-32')) {
        unsupported = true;
        message = 'There is no prebuilt package for this processor. Build Kinora from source.';
      } else if (chromeOS) {
        message = 'On ChromeOS, enable the Linux development environment and follow the Linux installation instructions.';
      }

      if (unsupported) {
        setButton('Build Kinora from source', anchor('build'));
      } else {
        const arch = os === 'macos' ? 'universal' : os === 'android' ? 'arm64' : architecture;
        const asset = release?.assets[platform.package + '-' + arch];
        setButton(
          asset ? 'Download for ' + platform.name : 'Install on ' + platform.name,
          asset || anchor(os),
          asset && onDownloadPage ? platform.detail + ' · ' + platform.arch[arch] : '',
        );
        const match = document.querySelector('#' + os + ' [data-platform-match="' + arch + '"]');
        if (match && !chromeOS) match.hidden = false;
      }
    }

    const deviceMessage = document.querySelector('[data-device-message]');
    if (message && deviceMessage) {
      deviceMessage.querySelector('[data-device-text]').textContent = message;
      deviceMessage.querySelector('[data-copy]').hidden = os !== 'mobile';
      deviceMessage.hidden = false;
    }

    const status = document.querySelector('[data-release-status]');
    if (release !== undefined) {
      const releaseText = release
        ? (release.prerelease ? 'Latest pre-release: ' : 'Latest release: ') + release.tag + '.'
        : 'v0.1.0-beta is not published yet.';
      status.textContent = !onDownloadPage && message ? message + ' ' + releaseText : releaseText;
      if (!release || !onDownloadPage) {
        const link = document.createElement('a');
        link.href = release ? downloadPage.href : anchor('build');
        link.textContent = release ? 'All download options' : 'Build from source';
        status.append(' ', link, '.');
      }
    } else if (message && !onDownloadPage && !status.textContent.startsWith(message)) {
      status.prepend(message + ' ');
    }

    for (const link of document.querySelectorAll('[data-asset]')) {
      const asset = release?.assets[link.dataset.asset];
      if (asset) link.href = asset;
    }

    const checksums = document.querySelector('[data-checksums]');
    if (checksums && release?.assets.sums) {
      checksums.href = release.assets.sums;
      checksums.hidden = false;
    }
  }

  const copy = document.querySelector('[data-copy]');
  copy?.addEventListener('click', async () => {
    const status = document.querySelector('[data-copy-status]');
    try {
      await navigator.clipboard.writeText(downloadPage.href);
      copy.textContent = 'Link copied';
      status.textContent = 'Download page link copied.';
    } catch {
      const input = document.querySelector('.copy-url');
      input.value = downloadPage.href;
      input.hidden = false;
      input.focus();
      input.select();
      status.textContent = 'The download page link is selected. Copy it from the text field.';
    }
  });

  const device = detectPlatform();
  const identified = detectArchitecture(device);
  identified.then((result) => update(result, undefined));
  Promise.all([identified, fetchRelease()]).then(([result, release]) => {
    if (release !== undefined) update(result, release);
  });
})();
