//! The page helper, installed per document in the app's own content world (page scripts are off).
//! Everything that touches message bodies goes through `roots()`: each `.rm-body` has an open
//! shadow root, and links, selections and hit tests must look inside.

pub const WORLD: &str = "rune-mail";

pub const HELPER: &str = r#"
(function () {
  if (window.rm) return;
  // The document's theme follows the web view's appearance (the app sets that; `prefers-color-scheme`
  // follows it), including a change while the document is loading. Nothing about the theme is baked
  // into the built document, so there is no revision to go stale.
  var mq = window.matchMedia('(prefers-color-scheme: dark)');
  function applyTheme() {
    var e = document.documentElement;
    if (e) e.setAttribute('data-theme', mq.matches ? 'dark' : 'light');
  }
  applyTheme();
  new MutationObserver(function (_, o) {
    if (document.documentElement) { applyTheme(); o.disconnect(); }
  }).observe(document, { childList: true });
  mq.addEventListener('change', applyTheme);
  var state = { cursor: -1, hints: [], targets: {}, landing: -1, lastY: 0 };
  function roots() {
    var r = [document];
    var b = document.querySelectorAll('.rm-body');
    for (var i = 0; i < b.length; i++) if (b[i].shadowRoot) r.push(b[i].shadowRoot);
    return r;
  }
  function anchors() {
    var out = [];
    roots().forEach(function (r) {
      var a = r.querySelectorAll('a[href]');
      for (var i = 0; i < a.length; i++) out.push(a[i]);
    });
    return out;
  }
  function msg(i) { return document.getElementById('rm-msg-' + i); }
  function msgs() { return document.querySelectorAll('details.rm-msg'); }
  // The native reader header already shows the subject for a single message.
  function updateSubject() {
    var subject = document.querySelector('h1.rm-subject');
    if (subject) subject.hidden = msgs().length === 1;
  }
  document.addEventListener('DOMContentLoaded', updateSubject);
  function setCursor(i) {
    state.cursor = i;
    msgs().forEach(function (d) {
      var on = d.id === 'rm-msg-' + i;
      d.style.outline = on ? '2px solid var(--accent)' : '';
      d.style.outlineOffset = on ? '-1px' : '';
    });
    return i;
  }
  function setExpanded(list) {
    var set = {};
    list.forEach(function (i) { set[i] = true; });
    msgs().forEach(function (d) { d.open = !!set[parseInt(d.id.slice(7), 10)]; });
    return list.length;
  }
  // The view may be resized after the page lands (the reader pane moves the container into place):
  // until the reader scrolls on their own, landing again keeps the message at the top.
  function reland() {
    var d = state.landing >= 0 && msg(state.landing);
    if (d) { d.scrollIntoView({ block: 'start' }); state.lastY = window.scrollY; }
  }
  window.addEventListener('resize', reland);
  // Any scroll the app did not make itself (wheel, trackpad, scrollbar, keys WebKit handles) is the
  // reader's: stop landing again, and take the labels down (they would sit on moved links).
  window.addEventListener('wheel', function () { state.landing = -1; hintsClear(); }, { passive: true });
  window.addEventListener('scroll', function () {
    if (Math.abs(window.scrollY - state.lastY) > 1.5) state.landing = -1;
  }, { passive: true });
  function position() {
    var ds = msgs();
    for (var i = 0; i < ds.length; i++) {
      var r = ds[i].getBoundingClientRect();
      if (r.bottom > 0) return JSON.stringify({ i: i, off: -r.top });
    }
    return JSON.stringify({ i: 0, off: 0 });
  }
  function restore(p) {
    var d = msg(p.i);
    if (!d) return -1;
    window.scrollTo(0, window.scrollY + d.getBoundingClientRect().top + p.off);
    return Math.round(window.scrollY);
  }
  function loadImages(scope) {
    (scope || document).querySelectorAll('.rm-body').forEach(function (b) {
      if (!b.shadowRoot) return;
      b.shadowRoot.querySelectorAll('img[src^="rm-image:"]').forEach(function (img) {
        var src = img.getAttribute('src').slice('rm-image:'.length);
        if (!/^https?:\/\//.test(src)) return;
        img.referrerPolicy = 'no-referrer';
        img.src = src;
      });
    });
  }
  function append(html, shown) {
    var t = document.createElement('div');
    t.setHTMLUnsafe(html);
    while (t.firstElementChild) {
      var n = t.firstElementChild;
      document.body.appendChild(n);
      if (shown) loadImages(n);
    }
    updateSubject();
    return 1;
  }
  function scrollToMessage(i) {
    var d = msg(i);
    if (!d) return -1;
    state.landing = i;
    d.scrollIntoView({ block: 'start' });
    state.lastY = window.scrollY;
    return Math.round(window.scrollY);
  }
  function replace(i, html, shown) {
    var old = msg(i);
    if (!old) return false;
    var t = document.createElement('div');
    t.setHTMLUnsafe(html);
    var n = t.firstElementChild;
    if (!n) return false;
    n.open = old.open;
    old.replaceWith(n);
    if (shown) loadImages(n);
    if (state.cursor === i) setCursor(i);
    return true;
  }
  function deep(x, y) {
    var el = document.elementFromPoint(x, y);
    while (el && el.shadowRoot) {
      var inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
    }
    return el;
  }
  function hit(x, y) {
    var el = deep(x, y);
    var a = el && el.closest ? el.closest('a[href]') : null;
    return a ? (a.getAttribute('href') || '') : '';
  }
  function hintsClear() {
    var h = document.getElementById('rm-hints');
    if (h) h.remove();
    state.hints = [];
    return 0;
  }
  // A link inside a closed <details> (a collapsed message or quote) is laid out but not visible.
  function hidden(a) {
    var n = a;
    while (n) {
      var p = n.parentNode;
      if (p && p.nodeType === 11) { n = p.host; continue; }
      if (n.nodeName === 'DETAILS' && !n.open) {
        var inSummary = false;
        for (var q = a; q && q !== n; q = q.parentNode && q.parentNode.nodeType === 11 ? q.parentNode.host : q.parentNode) {
          if (q.nodeName === 'SUMMARY' && q.parentNode === n) inSummary = true;
        }
        if (!inSummary) return true;
      }
      n = p;
    }
    return false;
  }
  function selectMessage(i) {
    var d = msg(i);
    var body = d && d.querySelector('.rm-body');
    var root = body && body.shadowRoot;
    var el = root && (root.querySelector('.rm-email') || root.lastElementChild);
    if (!el) return -1;
    var s = window.getSelection();
    s.removeAllRanges();
    s.selectAllChildren(el);
    return String(s).length;
  }
  // The point a label is drawn at and a click would land on: inside the intersection of one of the
  // link's boxes, every clipping ancestor and the viewport, where the link itself is what the hit test
  // returns. Links that are clipped away, covered at that point, transparent or pointer-transparent
  // have none, so a label never sits on a link the reader cannot see, and never on another link.
  // Rendered so the reader could see it: not hidden by visibility, not (nearly) transparent anywhere up
  // the composed tree.
  function seen(a) {
    if (getComputedStyle(a).visibility !== 'visible') return false;
    var o = 1;
    for (var n = a; n; ) {
      if (n.nodeType === 1) o *= parseFloat(getComputedStyle(n).opacity);
      var p = n.parentNode;
      n = p && p.nodeType === 11 ? p.host : p;
    }
    return o > 0.1;
  }
  function clipRect(a, r) {
    var x0 = Math.max(r.left, 0), x1 = Math.min(r.right, window.innerWidth);
    var y0 = Math.max(r.top, 0), y1 = Math.min(r.bottom, window.innerHeight);
    for (var n = a; n; ) {
      if (n.nodeType === 1 && n !== a) {
        var cs = getComputedStyle(n);
        if (cs.overflowX !== 'visible' || cs.overflowY !== 'visible' || n.classList.contains('rm-clip')) {
          var c = n.getBoundingClientRect();
          x0 = Math.max(x0, c.left); x1 = Math.min(x1, c.right);
          y0 = Math.max(y0, c.top); y1 = Math.min(y1, c.bottom);
        }
      }
      var p = n.parentNode;
      n = p && p.nodeType === 11 ? p.host : p;
    }
    return x1 - x0 < 1 || y1 - y0 < 1 ? null : { x0: x0, x1: x1, y0: y0, y1: y1 };
  }
  function reachable(a) {
    if (!seen(a)) return null;
    var rs = a.getClientRects();
    for (var i = 0; i < rs.length; i++) {
      var c = clipRect(a, rs[i]);
      if (!c) continue;
      var tries = [[0.5, 0.5], [0.1, 0.1], [0.9, 0.1], [0.1, 0.9], [0.9, 0.9]];
      for (var k = 0; k < tries.length; k++) {
        var x = c.x0 + (c.x1 - c.x0) * tries[k][0], y = c.y0 + (c.y1 - c.y0) * tries[k][1];
        var el = deep(x, y);
        if (el && el.closest && el.closest('a[href]') === a) return { x: x, y: y, c: c };
      }
    }
    return null;
  }
  function hintsCollect() {
    hintsClear();
    state.targets = {};
    var out = [];
    anchors().forEach(function (a) {
      var href = a.getAttribute('href') || '';
      if (href.indexOf('rm-link:') !== 0 || hidden(a)) return;
      var p = reachable(a);
      if (!p) return;
      var n = parseInt(href.slice(8), 10);
      state.hints.push({ a: a, n: n, p: p });
      state.targets[n] = { a: a, x: p.x, y: p.y };
      out.push(n);
    });
    return JSON.stringify(out);
  }
  // The chosen link is checked once more right before it opens: still the same anchor, still the
  // one at the point its label was placed.
  function verify(n) {
    var t = state.targets[n];
    if (!t || !t.a.isConnected || t.a.getAttribute('href') !== 'rm-link:' + n) return '0';
    var el = deep(t.x, t.y);
    return el && el.closest && el.closest('a[href]') === t.a ? '1' : '0';
  }
  // The selection as HTML and text. A selection inside a message body lives in its shadow root, which
  // `getRangeAt` hides; composed ranges expose it. The app rewrites the link tokens before copying.
  function selection() {
    var s = window.getSelection();
    var text = s ? String(s) : '';
    var html = '';
    if (text) {
      try {
        var roots = [];
        document.querySelectorAll('.rm-body').forEach(function (b) { if (b.shadowRoot) roots.push(b.shadowRoot); });
        var rs;
        try { rs = s.getComposedRanges({ shadowRoots: roots }); } catch (e) { rs = s.getComposedRanges.apply(s, roots); }
        // Elements that are not rendered (display:none by style or class, hidden, transparent) are
        // marked on the originals, so the clone can drop them: styles do not travel with the copy.
        var marked = [];
        [document].concat(roots).forEach(function (r) {
          r.querySelectorAll('*').forEach(function (e) {
            if (e.checkVisibility && !e.checkVisibility({ opacityProperty: true, visibilityProperty: true })) {
              e.setAttribute('data-rm-hidden', '');
              marked.push(e);
            }
          });
        });
        var d = document.createElement('div');
        for (var i = 0; i < rs.length; i++) {
          var sr = rs[i];
          if (sr.startContainer.getRootNode() !== sr.endContainer.getRootNode()) continue;
          var r = document.createRange();
          r.setStart(sr.startContainer, sr.startOffset);
          r.setEnd(sr.endContainer, sr.endOffset);
          d.appendChild(r.cloneContents());
        }
        d.querySelectorAll('[data-rm-hidden]').forEach(function (e) { e.remove(); });
        html = d.innerHTML;
      } catch (e) { html = ''; }
      document.querySelectorAll('[data-rm-hidden]').forEach(function (e) { e.removeAttribute('data-rm-hidden'); });
      document.querySelectorAll('.rm-body').forEach(function (b) {
        if (b.shadowRoot) b.shadowRoot.querySelectorAll('[data-rm-hidden]').forEach(function (e) { e.removeAttribute('data-rm-hidden'); });
      });
    }
    return JSON.stringify({ html: html, text: text });
  }
  function hintsShow(labels) {
    var host = document.createElement('div');
    host.id = 'rm-hints';
    host.style.cssText = 'position:fixed;left:0;top:0;width:0;height:0;z-index:2147483647;pointer-events:none';
    labels.forEach(function (l, i) {
      var h = state.hints[i];
      if (!h) return;
      var s = document.createElement('span');
      s.textContent = l.toUpperCase();
      // Keep the label inside the link's own visible area where that still lands on the link.
      var lx = h.p.x, ly = h.p.y, c = h.p.c;
      var nx = Math.max(c.x0, Math.min(h.p.x, c.x1 - 15)), ny = Math.max(c.y0, Math.min(h.p.y, c.y1 - 17));
      var at = deep(nx, ny);
      if (at && at.closest && at.closest('a[href]') === h.a) { lx = nx; ly = ny; }
      s.setAttribute('data-label', l);
      s.style.cssText = 'position:fixed;left:' + lx + 'px;top:' + ly +
        'px;font:600 11px/1 ui-monospace,Menlo,monospace;padding:2px 3px;background:#ffd43b;color:#1a1a1a;' +
        'border:1px solid #b08800;border-radius:3px;pointer-events:none';
      host.appendChild(s);
    });
    document.body.appendChild(host);
    return host.childNodes.length;
  }
  function hintsFilter(typed) {
    var host = document.getElementById('rm-hints');
    if (!host) return 0;
    var shown = 0;
    host.childNodes.forEach(function (s) {
      var on = s.getAttribute('data-label').indexOf(typed) === 0;
      s.style.display = on ? '' : 'none';
      if (on) shown++;
    });
    return shown;
  }
  window.rm = {
    setCursor: setCursor, setExpanded: setExpanded, scrollToMessage: scrollToMessage, replace: replace,
    position: position, restore: restore, append: append, loadImages: loadImages,
    hit: hit, verify: verify, selection: selection, selectMessage: selectMessage, hintsCollect: hintsCollect, hintsShow: hintsShow, hintsFilter: hintsFilter, hintsClear: hintsClear,
    scrollBy: function (dy) { state.landing = -1; window.scrollBy(0, dy); state.lastY = window.scrollY; return window.scrollY; },
    scrollTo: function (y) { state.landing = -1; window.scrollTo(0, y < 0 ? document.documentElement.scrollHeight : y); state.lastY = window.scrollY; return window.scrollY; }
  };
})();
"#;
