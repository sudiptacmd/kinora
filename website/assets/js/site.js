(function () {
  var reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
  var doc = document;
  var script = doc.currentScript;

  /* ---------- reveal ---------- */
  var rv = doc.querySelectorAll('.rv');
  if ('IntersectionObserver' in window && !reduce) {
    var io = new IntersectionObserver(function (es) {
      es.forEach(function (e) { if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); } });
    }, { rootMargin: '0px 0px -8% 0px' });
    rv.forEach(function (el) { io.observe(el); });
  } else {
    rv.forEach(function (el) { el.classList.add('in'); });
  }

  /* ---------- carousel ---------- */
  doc.querySelectorAll('[data-carousel]').forEach(function (c) {
    var t = c.querySelector('.track');
    function step(d) {
      var s = t.querySelector('.slide');
      t.scrollBy({ left: d * (s.getBoundingClientRect().width + 20), behavior: reduce ? 'auto' : 'smooth' });
    }
    c.querySelector('[data-prev]').addEventListener('click', function () { step(-1); });
    c.querySelector('[data-next]').addEventListener('click', function () { step(1); });
    t.addEventListener('keydown', function (e) {
      if (e.key === 'ArrowRight') { step(1); e.preventDefault(); }
      else if (e.key === 'ArrowLeft') { step(-1); e.preventDefault(); }
    });
  });

  /* ---------- mobile menu (JS-only; without JS the nav scrolls horizontally) ---------- */
  (function () {
    var nav = doc.querySelector('.site-header .nav');
    if (!nav) return;
    var wrap = nav.parentNode;
    var btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'nav-toggle';
    btn.setAttribute('aria-expanded', 'false');
    btn.setAttribute('aria-controls', 'site-nav');
    btn.innerHTML = '<span class="sr-only">Menu</span><span class="bars" aria-hidden="true"></span>';
    nav.id = 'site-nav';
    wrap.insertBefore(btn, nav);
    var mq = matchMedia('(max-width: 860px)');
    function set(open, focusBtn) {
      btn.setAttribute('aria-expanded', open ? 'true' : 'false');
      wrap.classList.toggle('nav-open', open);
      if (!open && focusBtn) btn.focus();
    }
    btn.addEventListener('click', function () { set(btn.getAttribute('aria-expanded') !== 'true'); });
    doc.addEventListener('keydown', function (e) {
      if (e.key === 'Escape' && btn.getAttribute('aria-expanded') === 'true') set(false, true);
    });
    doc.addEventListener('click', function (e) {
      if (btn.getAttribute('aria-expanded') === 'true' && !wrap.contains(e.target)) set(false);
    });
    nav.addEventListener('click', function (e) { if (e.target.closest('a')) set(false); });
    function sync() { if (!mq.matches) set(false); }
    if (mq.addEventListener) mq.addEventListener('change', sync); else mq.addListener(sync);
  })();

  /* ---------- scrollable tables / code: keyboard access + hint ---------- */
  (function () {
    var els = doc.querySelectorAll('.tbl, pre');
    function check() {
      els.forEach(function (el) {
        var over = el.scrollWidth > el.clientWidth + 1;
        if (over) {
          el.setAttribute('tabindex', '0');
          if (!el.getAttribute('role')) { el.setAttribute('role', 'region'); }
          if (!el.getAttribute('aria-label')) {
            var cap = el.querySelector('caption');
            el.setAttribute('aria-label', (cap ? cap.textContent.trim().slice(0, 60) : (el.tagName === 'PRE' ? 'Code' : 'Table')) + ', scrollable');
          }
        } else if (el.getAttribute('tabindex') === '0') { el.removeAttribute('tabindex'); }
        if (el.classList.contains('tbl')) {
          var h = el.previousElementSibling;
          if (over && !(h && h.classList.contains('tbl-hint'))) {
            h = doc.createElement('p'); h.className = 'tbl-hint'; h.setAttribute('aria-hidden', 'true');
            h.textContent = 'Swipe sideways to see every column \u2192';
            el.parentNode.insertBefore(h, el);
          }
          if (h && h.classList.contains('tbl-hint')) h.classList.toggle('on', over);
        }
      });
    }
    if (els.length) { check(); window.addEventListener('resize', check); }
  })();

  /* ---------- OS detection + direct download ---------- */
  var buttons = doc.querySelectorAll('[data-dl]');
  var cardBtns = doc.querySelectorAll('[data-dl-asset]');
  if (!buttons.length && !cardBtns.length) return;

  var ROOT = script && script.src ? new URL('../../', script.src).href : '/kinora/';
  var DL_PAGE = ROOT + 'download/';
  var RELEASES = 'https://github.com/sudiptacmd/kinora/releases';
  // The list endpoint (not /releases/latest) so a pre-release such as v0.1.0-beta is offered while no stable
  // release exists. Newest stable wins once there is one.
  var API = 'https://api.github.com/repos/sudiptacmd/kinora/releases?per_page=10';
  var KEY = 'kinora.release.v2';
  var ASSETS = {
    msi: /-windows-x64\.msi$/i,
    zip: /-windows-x64\.zip$/i,
    dmg: /-macos-aarch64\.dmg$/i,
    appimage: /-linux-x86_64\.AppImage$/i,
    targz: /-linux-x86_64\.tar\.gz$/i,
    sums: /^SHA256SUMS$/
  };
  var OSNAME = { windows: 'Windows', macos: 'macOS', linux: 'Linux' };
  var FMT = { msi: 'MSI', zip: 'Portable zip', dmg: 'DMG', appimage: 'AppImage', targz: 'tar.gz' };
  var PRIMARY = { windows: 'msi', macos: 'dmg', linux: 'appimage' };
  var OTHER = { windows: 'zip', macos: null, linux: 'targz' };

  function store(get, val) {
    try {
      if (get) return JSON.parse(sessionStorage.getItem(KEY));
      sessionStorage.setItem(KEY, JSON.stringify(val));
    } catch (e) { /* storage unavailable */ }
    return null;
  }

  function fetchRelease() {
    var c = store(true);
    if (c && c.exp > Date.now()) return Promise.resolve(c.d);
    if (!window.fetch) return Promise.resolve(null);
    var ctl = window.AbortController ? new AbortController() : null;
    var timer = setTimeout(function () { if (ctl) ctl.abort(); }, 4000);
    return Promise.race([
      fetch(API, { headers: { Accept: 'application/vnd.github+json' }, signal: ctl ? ctl.signal : undefined })
        .then(function (r) {
          if (r.status === 404) { var n = { none: true }; store(false, { exp: Date.now() + 300000, d: n }); return n; }
          if (!r.ok) return null;
          return r.json().then(function (list) {
            list = Array.isArray(list) ? list.filter(function (x) { return x && !x.draft; }) : [];
            var j = list.filter(function (x) { return !x.prerelease; })[0] || list[0];
            if (!j) { var n0 = { none: true }; store(false, { exp: Date.now() + 300000, d: n0 }); return n0; }
            var d = { tag: String(j.tag_name || ''), pre: !!j.prerelease, url: String(j.html_url || ''), assets: {} };
            (j.assets || []).forEach(function (a) {
              Object.keys(ASSETS).forEach(function (k) {
                if (!d.assets[k] && ASSETS[k].test(a.name) && /^https:\/\//.test(a.browser_download_url)) {
                  d.assets[k] = { url: a.browser_download_url, size: a.size };
                }
              });
            });
            if (!d.tag || !Object.keys(d.assets).length) return null;
            store(false, { exp: Date.now() + 3600000, d: d });
            return d;
          });
        })
        .catch(function () { return null; }),
      new Promise(function (res) { setTimeout(function () { res(null); }, 4200); })
    ]).then(function (v) { clearTimeout(timer); return v; });
  }

  function detect() {
    var uad = navigator.userAgentData || null;
    var ua = navigator.userAgent || '';
    var plat = (uad && uad.platform) || navigator.platform || '';
    var res = { os: 'unknown', arch: 'unknown', chromeos: false };
    if (/CrOS|Chrome OS/i.test(ua + ' ' + plat)) { res.os = 'linux'; res.chromeos = true; }
    else if (/Android|iPhone|iPad|iPod/i.test(ua) || (uad && uad.mobile) || /^(Android|iOS)$/i.test(plat) ||
      (/Mac/i.test(plat) && navigator.maxTouchPoints > 1)) res.os = 'mobile';
    else if (/Win/i.test(plat) || /Windows/i.test(ua)) res.os = 'windows';
    else if (/Mac/i.test(plat) || /Macintosh|Mac OS X/i.test(ua)) res.os = 'macos';
    else if (/Linux|X11|BSD/i.test(plat + ' ' + ua)) res.os = 'linux';
    if (/aarch64|arm64|armv\d/i.test(ua) && res.os === 'linux') res.arch = 'arm';
    var p = (uad && uad.getHighEntropyValues)
      ? uad.getHighEntropyValues(['architecture', 'bitness']).then(function (h) {
          if (h.architecture === 'arm') res.arch = 'arm';
          else if (h.architecture === 'x86') res.arch = h.bitness === '32' ? 'x86-32' : 'x86';
        }).catch(function () {})
      : Promise.resolve();
    return p.then(function () { return res; });
  }

  function mb(n) {
    if (!n) return '';
    var m = n / 1048576;
    return (m < 10 ? m.toFixed(1) : Math.round(m)) + ' MB';
  }
  function bits(a, parts) { return parts.filter(Boolean).join(' · '); }

  var status = doc.createElement('div');
  status.className = 'sr-only';
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  doc.body.appendChild(status);

  function setBtn(el, main, sub, href) {
    var m = el.querySelector('.dl-main'), s = el.querySelector('.dl-sub');
    if (m) m.textContent = main; else el.textContent = main;
    if (s) s.textContent = sub || '';
    if (href) el.setAttribute('href', href);
    el.classList.toggle('has-sub', !!sub);
  }
  function link(href, text, cls) {
    var a = doc.createElement('a'); a.href = href; a.textContent = text; if (cls) a.className = cls; return a;
  }
  function fillList(el, items) {
    el.textContent = '';
    items.forEach(function (it, i) {
      if (i) { var s = doc.createElement('span'); s.setAttribute('aria-hidden', 'true'); s.textContent = ' · '; el.appendChild(s); }
      el.appendChild(it);
    });
  }

  function pageSection(os) {
    return DL_PAGE + '#' + os;
  }
  var onDownloadPage = !!doc.querySelector('[data-dl-panel]');
  function anchor(os) { return onDownloadPage ? '#' + os : pageSection(os); }

  function apply(env, rel) {
    var os = env.os;
    var released = rel && !rel.none;
    var A = released ? rel.assets : {};
    var ver = released ? rel.tag : '';
    var msgBox = doc.querySelector('[data-dl-msg]');
    var announce = '';

    function asset(k) {
      var a = A[k];
      return a ? { url: a.url, size: a.size, fmt: FMT[k], k: k } : null;
    }
    function assetLink(k, label) {
      var a = asset(k);
      return a ? link(a.url, (label || FMT[k]) + ' (' + mb(a.size) + ')') : null;
    }
    function otherPlatforms(skip) {
      var out = [];
      ['windows', 'macos', 'linux'].forEach(function (o) {
        if (o === skip) return;
        var a = asset(PRIMARY[o]);
        out.push(link(a ? a.url : (onDownloadPage ? '#' : DL_PAGE + '#') + o, OSNAME[o] + (o === 'macos' ? ' (Apple Silicon)' : '')));
      });
      return out;
    }

    /* the hero/primary buttons */
    buttons.forEach(function (btn) {
      var alt = btn.parentNode.querySelector('[data-dl-alt]') || (btn.closest('.btn-row') && btn.closest('.btn-row').parentNode.querySelector('[data-dl-alt]')) || doc.querySelector('[data-dl-alt]');
      var main, sub, href, extra = [];
      if (os === 'mobile') {
        main = 'Get Kinora for desktop'; sub = 'Windows · macOS · Linux'; href = onDownloadPage ? '#platforms' : DL_PAGE;
        if (alt) fillList(alt, [link(DL_PAGE + '#platforms', 'All platforms')]);
      } else if (os === 'unknown') {
        main = 'Download Kinora'; sub = released ? ver + ' · pick your platform' : 'Windows · macOS · Linux'; href = onDownloadPage ? '#platforms' : DL_PAGE;
        if (alt) fillList(alt, otherPlatforms(''));
      } else {
        var target = os;
        var unsupported = (os === 'macos' && env.arch === 'x86') || (os === 'linux' && (env.arch === 'arm' || env.arch === 'x86-32')) || (os === 'windows' && env.arch === 'x86-32');
        if (unsupported) {
          main = 'Build Kinora from source';
          sub = os === 'macos' ? 'Prebuilt DMG is Apple Silicon only' : 'No prebuilt package for this CPU';
          href = anchor('build');
          if (alt) fillList(alt, otherPlatforms(''));
        } else {
          var pa = released ? asset(PRIMARY[target]) : null;
          var label = env.chromeos ? 'Download for Linux' : 'Download for ' + OSNAME[target];
          if (pa) {
            main = label;
            sub = bits(0, [ver, pa.fmt, mb(pa.size), target === 'macos' ? 'Apple Silicon' : '']);
            href = pa.url;
            var o2 = OTHER[target] ? assetLink(OTHER[target], 'Also as ' + FMT[OTHER[target]]) : null;
            var list = [];
            if (o2) list.push(o2);
            list = list.concat(otherPlatforms(target));
            if (!onDownloadPage) list.push(link(DL_PAGE, 'All downloads'));
            list.push(link(anchor(target), 'Install help'));
            if (alt) fillList(alt, list);
          } else {
            main = label; sub = released ? 'See install options' : 'Install instructions'; href = anchor(target);
            if (alt) fillList(alt, otherPlatforms(target).concat([link(RELEASES, 'GitHub Releases')]));
          }
        }
      }
      setBtn(btn, main, sub, href);
      btn.removeAttribute('data-dl-pending');
      announce = main + (sub ? ', ' + sub : '');
    });

    /* version-aware text on the home hero */
    doc.querySelectorAll('[data-dl-meta]').forEach(function (m) {
      if (released) m.innerHTML = m.innerHTML.replace(/v[\d.]+ packages are being prepared/, 'Latest release: ' + ver.replace(/[<&]/g, ''));
    });
    doc.querySelectorAll('[data-unreleased]').forEach(function (e) { e.hidden = !!released; });
    doc.querySelectorAll('[data-released]').forEach(function (e) { e.hidden = !released; });
    doc.querySelectorAll('[data-ver]').forEach(function (e) { e.textContent = ver; });

    /* mobile / unsupported messages */
    if (msgBox) {
      var msg = '';
      if (os === 'mobile') msg = 'Kinora is desktop-only for now; mobile apps are planned. Open this page on a Windows, macOS or Linux computer to download it, or copy the link.';
      else if (os === 'macos' && env.arch === 'x86') msg = 'The prebuilt macOS download is Apple Silicon only. On an Intel Mac, build Kinora from source.';
      else if (os === 'linux' && env.arch === 'arm') msg = 'Prebuilt Linux packages are x86_64 only. On ARM Linux, build Kinora from source.';
      else if (env.chromeos) msg = 'On ChromeOS, turn on the Linux development environment and follow the Linux instructions.';
      var t = msgBox.querySelector('[data-dl-msg-text]');
      if (t) t.textContent = msg;
      msgBox.hidden = !msg;
      var cp = msgBox.querySelector('[data-copy]');
      if (cp) cp.hidden = os !== 'mobile';
      announce += msg ? '. ' + msg : '';
    }
    status.textContent = announce;

    /* download-page cards */
    cardBtns.forEach(function (b) {
      var k = b.getAttribute('data-dl-asset');
      var a = released ? asset(k) : null;
      if (!a) return;
      setBtn(b, b.getAttribute('data-label') || 'Download ' + FMT[k], bits(0, [ver, mb(a.size)]), a.url);
      b.rel = 'noopener';
    });
    doc.querySelectorAll('[data-dl-sums]').forEach(function (b) {
      var a = released ? asset('sums') : null;
      if (a) { b.href = a.url; b.hidden = false; }
    });

    var plat = doc.querySelector('.platforms');
    if (plat && /^(windows|macos|linux)$/.test(os)) {
      var rec = doc.getElementById(os);
      if (rec) {
        rec.classList.add('is-rec');
        var pill = rec.querySelector('[data-rec]');
        if (pill) pill.hidden = false;
      }
    }
  }

  function boot() {
    var tmp = {};
    Promise.all([detect(), onlyIfNeeded()]).then(function (r) {
      apply(r[0], r[1]);
    }).catch(function () {});
    function onlyIfNeeded() { return fetchRelease().catch(function () { return null; }); }
    return tmp;
  }

  var copyBtn = doc.querySelector('[data-copy]');
  if (copyBtn) {
    copyBtn.addEventListener('click', function () {
      var t = DL_PAGE;
      function done(ok) { copyBtn.textContent = ok ? 'Link copied' : 'Press Ctrl+C to copy: ' + t; }
      if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(t).then(function () { done(true); }, function () { done(false); });
      else done(false);
    });
  }
  boot();
})();
