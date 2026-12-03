// Smaller Talk browser annotations. Rust evaluates this file followed by a call such as
// `(true, 3, false)` (enable, next number, benchmark automation). It always runs in Smaller
// Talk's own WebKit content world: the page's scripts cannot see `window.__smallerTalkAnnotate`
// or the message handler, and only trusted (real user) input events are acted on. It installs
// one controller and reuses it, so a second evaluation only changes the mode. Styles are set
// through the CSSOM, never a <style> element, so a strict content security policy does not
// block them.
(function (enable, next, automation) {
  var KEY = '__smallerTalkAnnotate';
  var HANDLER = 'smallerTalkAnnotation';
  var BLUE = '#1a73e8';
  var api = window[KEY];
  if (!api) {
    if (!enable) return 0;
    api = window[KEY] = install(automation === true);
  }
  api.setNext(next);
  api.setEnabled(enable);
  return api.count();

  function install(automation) {
    var host = document.createElement('div');
    host.setAttribute('data-smaller-talk-annotate', '');
    host.style.cssText =
      'all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none;';
    var root = host.attachShadow({ mode: 'closed' });
    var BOX = 'position:fixed;display:none;box-sizing:border-box;pointer-events:none;';
    function make(tag, css, parent) {
      var el = document.createElement(tag);
      el.style.cssText = css;
      (parent || root).appendChild(el);
      return el;
    }
    var marks = make('div', 'position:fixed;inset:0;pointer-events:none;');
    var hover = make('div', BOX + 'border:2px solid ' + BLUE + ';border-radius:2px;');
    var drag = make('div',
      BOX + 'border:2px dashed ' + BLUE + ';background:rgba(26,115,232,0.08);');
    var input = make('input',
      'position:fixed;display:none;pointer-events:auto;box-sizing:border-box;width:240px;' +
      'height:28px;font:13px -apple-system,sans-serif;padding:4px 6px;border:1px solid ' +
      BLUE + ';border-radius:4px;background:#fff;color:#111;outline:none;' +
      'box-shadow:0 2px 8px rgba(0,0,0,0.25);');
    input.placeholder = 'Comment: Enter saves, Esc cancels';

    var enabled = false, nextNumber = 1, serial = 0;
    var down = null, dragging = false, pending = null, saved = [];

    function place(el, r) {
      el.style.left = r.x + 'px';
      el.style.top = r.y + 'px';
      el.style.width = r.w + 'px';
      el.style.height = r.h + 'px';
      el.style.display = 'block';
    }
    function hide(el) { el.style.display = 'none'; }
    // Events from inside the closed shadow root are retargeted to the host.
    function ours(e) { return e.target === host; }
    function pick(x, y) {
      var el = document.elementFromPoint(x, y);
      return el && el !== host ? el : null;
    }
    function rectOf(el) {
      var r = el.getBoundingClientRect();
      return { x: r.left, y: r.top, w: r.width, h: r.height };
    }
    function span(a, b) {
      return {
        x: Math.min(a.x, b.x), y: Math.min(a.y, b.y),
        w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y)
      };
    }
    function chain(el) {
      var out = [];
      for (var n = el; n && n.nodeType === 1; n = n.parentElement) out.unshift(n);
      return out;
    }
    function selector(el) {
      return chain(el).map(function (n) {
        var tag = n.localName, parent = n.parentElement;
        if (!parent) return tag;
        var same = Array.prototype.filter.call(parent.children, function (c) {
          return c.localName === tag;
        });
        return same.length > 1 ? tag + ':nth-of-type(' + (same.indexOf(n) + 1) + ')' : tag;
      }).join(' > ');
    }
    function showInput(r) {
      var left = Math.max(4, Math.min(r.x, window.innerWidth - 244));
      var top = r.y + r.h + 6;
      if (top > window.innerHeight - 32) top = Math.max(4, r.y - 34);
      input.style.left = left + 'px';
      input.style.top = top + 'px';
      input.style.display = 'block';
      input.value = '';
      input.focus({ preventScroll: true });
    }
    function cancel() {
      pending = null;
      hide(input);
      hide(drag);
      hide(hover);
    }
    function reposition() {
      saved.forEach(function (m) {
        var r = m.el && m.el.isConnected ? rectOf(m.el) : {
          x: m.page.x - window.scrollX, y: m.page.y - window.scrollY, w: m.page.w, h: m.page.h
        };
        place(m.node, r);
      });
    }
    function label(m, n) {
      m.n = n;
      m.pin.textContent = String(n);
    }
    function save() {
      if (!pending) return;
      var comment = input.value.trim();
      if (!comment) { input.focus({ preventScroll: true }); return; }
      var p = pending, n = nextNumber++, id = 'm' + Date.now().toString(36) + '-' + (++serial);
      var node = make('div',
        BOX + 'border:2px ' + (p.kind === 'area' ? 'dashed ' : 'solid ') + BLUE + ';', marks);
      var pin = make('div',
        'position:absolute;left:-11px;top:-11px;width:20px;height:20px;border-radius:50%;' +
        'background:' + BLUE + ';color:#fff;font:bold 11px/20px -apple-system,sans-serif;' +
        'text-align:center;box-shadow:0 1px 3px rgba(0,0,0,0.4);', node);
      var mark = {
        id: id,
        el: p.kind === 'element' ? p.el : null,
        page: {
          x: p.rect.x + window.scrollX, y: p.rect.y + window.scrollY, w: p.rect.w, h: p.rect.h
        },
        node: node,
        pin: pin
      };
      label(mark, n);
      saved.push(mark);
      reposition();
      var message = {
        id: id, n: n, kind: p.kind, url: location.href, frame: 'top',
        viewport: { w: window.innerWidth, h: window.innerHeight }
      };
      if (p.kind === 'element') {
        message.point = { x: Math.round(p.point.x), y: Math.round(p.point.y) };
        message.selector = selector(p.el);
        message.tag = p.el.localName;
        message.text = (p.el.innerText || p.el.textContent || '').replace(/\s+/g, ' ')
          .trim().slice(0, 80);
      } else {
        message.rect = { x: p.rect.x, y: p.rect.y, w: p.rect.w, h: p.rect.h };
      }
      message.comment = comment;
      cancel();
      // Two frames, so the pin and outline are painted before Rust takes the snapshot.
      requestAnimationFrame(function () {
        requestAnimationFrame(function () {
          window.webkit.messageHandlers[HANDLER].postMessage(JSON.stringify(message));
        });
      });
    }

    function block(e) {
      e.preventDefault();
      e.stopImmediatePropagation();
    }
    // Events the page synthesizes (isTrusted false) never select, save or cancel anything.
    function onDown(e) {
      if (!e.isTrusted || ours(e)) return;
      block(e);
      if (e.button !== 0) return;
      if (pending) cancel();
      down = { x: e.clientX, y: e.clientY };
      dragging = false;
    }
    function onMove(e) {
      if (!e.isTrusted || ours(e)) return;
      e.stopImmediatePropagation();
      var at = { x: e.clientX, y: e.clientY };
      if (down) {
        if (!dragging && Math.hypot(at.x - down.x, at.y - down.y) > 6) {
          dragging = true;
          hide(hover);
        }
        if (dragging) place(drag, span(down, at));
      } else if (!pending) {
        var el = pick(at.x, at.y);
        if (el) place(hover, rectOf(el)); else hide(hover);
      }
    }
    function onUp(e) {
      if (!e.isTrusted || ours(e)) return;
      block(e);
      if (!down) return;
      var start = down;
      down = null;
      if (dragging) {
        dragging = false;
        var r = span(start, { x: e.clientX, y: e.clientY });
        pending = { kind: 'area', rect: r };
        place(drag, r);
      } else {
        var el = pick(start.x, start.y);
        if (!el) return;
        pending = { kind: 'element', el: el, rect: rectOf(el), point: start };
        place(hover, pending.rect);
      }
      showInput(pending.rect);
    }
    function onClick(e) { if (e.isTrusted && !ours(e)) block(e); }
    function onPointer(e) { if (e.isTrusted && !ours(e)) e.stopImmediatePropagation(); }
    function onKey(e) {
      if (!e.isTrusted) return;
      if (ours(e)) {
        // Keep typing (the default action) but hide the keys from the page.
        e.stopImmediatePropagation();
        if (e.type !== 'keydown' || e.isComposing) return;
        if (e.key === 'Enter') { e.preventDefault(); save(); }
        else if (e.key === 'Escape') { e.preventDefault(); cancel(); }
      } else if (e.type === 'keydown' && e.key === 'Escape' && pending) {
        block(e);
        cancel();
      }
    }

    var modal = [
      ['mousedown', onDown], ['mousemove', onMove], ['mouseup', onUp],
      ['click', onClick], ['dblclick', onClick], ['auxclick', onClick], ['contextmenu', onClick],
      ['pointerdown', onPointer], ['pointerup', onPointer], ['pointermove', onPointer],
      ['keydown', onKey], ['keyup', onKey], ['keypress', onKey]
    ];
    // Pins follow the page whether or not the mode is on.
    window.addEventListener('scroll', reposition, true);
    window.addEventListener('resize', reposition, true);
    document.documentElement.appendChild(host);

    var api = {
      count: function () { return saved.length; },
      setNext: function (n) { if (typeof n === 'number' && n > 0) nextNumber = n; },
      setEnabled: function (on) {
        if (on === enabled) return;
        enabled = on;
        modal.forEach(function (l) {
          if (on) window.addEventListener(l[0], l[1], true);
          else window.removeEventListener(l[0], l[1], true);
        });
        if (!on) {
          down = null;
          dragging = false;
          cancel();
        }
      },
      // Keep only the listed marks, with the numbers given: [[id, n], ...]. Numbers are
      // fixed per comment, so a delete leaves a gap rather than renumbering.
      sync: function (keep, n) {
        var numbers = {};
        keep.forEach(function (k) { numbers[k[0]] = k[1]; });
        saved = saved.filter(function (m) {
          if (numbers[m.id] === undefined) { m.node.remove(); return false; }
          label(m, numbers[m.id]);
          return true;
        });
        api.setNext(n);
        return saved.length;
      }
    };
    // Only the benchmark driver gets a mouse-less save path.
    if (automation) {
      // Save one annotation: an area, or the element at (x, y).
      api.automate = function (area, x, y, w, h, comment) {
        if (!enabled) return false;
        if (area) {
          pending = { kind: 'area', rect: { x: x, y: y, w: w, h: h } };
        } else {
          var el = pick(x, y);
          if (!el) return false;
          pending = { kind: 'element', el: el, rect: rectOf(el), point: { x: x, y: y } };
        }
        input.value = comment;
        save();
        return true;
      };
    }
    return api;
  }
})
