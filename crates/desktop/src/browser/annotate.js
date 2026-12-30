// Smaller Talk browser annotations. Rust evaluates this file followed by a call such as
// `(true, 3, false)` (enable, next number, benchmark automation). It always runs in Smaller
// Talk's own WebKit content world: the page's scripts cannot see `window.__smallerTalkAnnotate`
// or the message handler, and only trusted (real user) input events are acted on. It installs
// one controller and reuses it, so a second evaluation only changes the mode. Styles are set
// through the CSSOM, never a <style> element, so a strict content security policy does not
// block them.
//
// A mark is drawn only on the page it was made on, and only while what it points at is still
// there and visible. The page's own `history` calls cannot be seen from this world and must
// not be patched, so while there is something to draw, DOM changes and a slow timer keep the
// outlines in step. With nothing to draw, neither runs.
(function (enable, next, automation) {
  var KEY = '__smallerTalkAnnotate';
  var HANDLER = 'smallerTalkAnnotation';
  var BLUE = '#1a73e8';
  // Catches what raises no DOM change: history.pushState, CSS movement, late layout.
  var TICK_MS = 200;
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
    var timer = null, observer = null, frame = 0, drawn = '';
    // Set when a removed anchor is worth looking for again.
    var changed = true, page = '';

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
    // The deepest element at the point, looking inside open shadow roots. A shape inside an
    // <svg> counts as the svg, and an icon inside a link or button as that link or button.
    function pick(x, y) {
      var el = document.elementFromPoint(x, y);
      if (!el || el === host) return null;
      for (var i = 0; i < 20 && el.shadowRoot; i++) {
        var inner = el.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === el) break;
        el = inner;
      }
      if (el.ownerSVGElement) {
        el = el.ownerSVGElement;
        while (el.ownerSVGElement) el = el.ownerSVGElement;
      }
      if (el.localName === 'svg' && el.parentElement) {
        var control = el.parentElement.closest('a, button, [role="button"], summary, label');
        if (control) el = control;
      }
      return el;
    }
    function rectOf(el) {
      var r = el.getBoundingClientRect();
      return { x: r.left, y: r.top, w: r.width, h: r.height };
    }
    // A plain "#section" jump stays on the same page; "#/route" and "#!route" do not.
    function pageKey() {
      var url = location.href, at = url.indexOf('#');
      return at < 0 || /^#[\/!]/.test(url.slice(at)) ? url : url.slice(0, at);
    }
    // Opacity counts only for an element that could be seen when it was picked: pages also
    // hit-test transparent controls laid over their own artwork.
    function visible(el, opacity) {
      if (!el.getClientRects().length) return false;
      if (el.checkVisibility) {
        return el.checkVisibility({ checkOpacity: opacity, checkVisibilityCSS: true });
      }
      return getComputedStyle(el).visibility !== 'hidden';
    }
    // What an element must still look like to count as the same one after the page rebuilt
    // it. Null for an element with nothing to tell it apart from its neighbours.
    function signature(el) {
      var text = clean(el.textContent, 200);
      var names = ['id', 'href', 'src', 'alt', 'name', 'type', 'aria-label', 'title',
        'placeholder', 'data-testid'];
      var values = names.map(function (name) { return el.getAttribute(name) || ''; });
      if (!text && !values.some(Boolean)) return null;
      return JSON.stringify([el.localName, text].concat(values));
    }
    function anchor(el) {
      return {
        el: el, selector: selector(el), signature: signature(el), opaque: visible(el, true)
      };
    }
    // A removed anchor may come back, as when a single-page app returns to a route and
    // renders it again. Take only an identical element at the same place in the document.
    function reattach(a) {
      if (!a.signature) return false;
      var found;
      try { found = document.querySelector(a.selector); } catch (e) { return false; }
      if (!found || signature(found) !== a.signature) return false;
      a.el = found;
      return true;
    }
    // Where a mark belongs in the viewport right now, or null if it must not be drawn.
    function locate(t, here) {
      if (t.url !== here) return null;
      var a = t.anchor;
      if (!a) {
        return {
          x: t.page.x - window.scrollX, y: t.page.y - window.scrollY, w: t.page.w, h: t.page.h
        };
      }
      if (!a.el.isConnected && !(changed && reattach(a))) return null;
      if (!visible(a.el, a.opaque)) return null;
      var r = rectOf(a.el);
      if (t.kind === 'element') return r;
      // A dragged area keeps its offset from an element it covers.
      return { x: r.x + t.dx, y: r.y + t.dy, w: t.page.w, h: t.page.h };
    }
    // What a new mark remembers: its page and what it is attached to.
    function target(kind, el, r) {
      var t = {
        kind: kind, url: pageKey(), anchor: null, dx: 0, dy: 0,
        page: { x: r.x + window.scrollX, y: r.y + window.scrollY, w: r.w, h: r.h }
      };
      if (el) {
        t.anchor = anchor(el);
        var at = rectOf(el);
        t.dx = r.x - at.x;
        t.dy = r.y - at.y;
      }
      return t;
    }
    function span(a, b) {
      return {
        x: Math.min(a.x, b.x), y: Math.min(a.y, b.y),
        w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y)
      };
    }
    // Ancestors from the document down to `el`, crossing shadow roots.
    function chain(el) {
      var out = [];
      for (var n = el; n && n.nodeType === 1;) {
        out.unshift(n);
        var up = n.parentElement;
        if (!up) {
          var rootNode = n.getRootNode && n.getRootNode();
          up = rootNode && rootNode.host ? rootNode.host : null;
        }
        n = up;
      }
      return out;
    }
    function ident(text) { return /^[A-Za-z_][\w-]*$/.test(text); }
    // A readable selector: tags with their id and first classes (what a developer greps
    // for), plus :nth-of-type where siblings share a tag. It starts at the nearest id.
    function selector(el) {
      var nodes = chain(el), parts = [];
      for (var i = nodes.length - 1; i >= 0; i--) {
        var n = nodes[i], part = n.localName, parent = n.parentElement;
        var id = n.getAttribute('id'), scope = n.getRootNode ? n.getRootNode() : document;
        if (id && ident(id) && scope.querySelectorAll &&
          scope.querySelectorAll('#' + id).length === 1 && scope === document) {
          parts.unshift(part + '#' + id);
          break;
        }
        var classes = (n.getAttribute('class') || '').split(/\s+/).filter(ident).slice(0, 3);
        if (classes.length) part += '.' + classes.join('.');
        if (parent) {
          var same = Array.prototype.filter.call(parent.children, function (c) {
            return c.localName === n.localName;
          });
          if (same.length > 1) part += ':nth-of-type(' + (same.indexOf(n) + 1) + ')';
        } else if (i > 0) {
          part = '>>> ' + part; // First element inside a shadow root.
        }
        parts.unshift(part);
      }
      return parts.join(' > ').replace(/> >>> /g, '>>> ');
    }
    function clean(text, max) {
      return (text || '').replace(/\s+/g, ' ').trim().slice(0, max);
    }
    function textOf(el, max) {
      var label = el.getAttribute('aria-label') || el.getAttribute('alt') ||
        el.getAttribute('placeholder') || el.getAttribute('title') || '';
      return clean(el.innerText || el.textContent || label, max);
    }
    // The element's own markup: its opening tag in full, its content cut short. Values the
    // user typed are not attributes, so they are not included; a password or hidden input's
    // value attribute is removed.
    function openTag(el) {
      var html = el.outerHTML || '';
      var open = html.slice(0, html.indexOf('>') + 1).replace(/\s+/g, ' ');
      if (el.localName === 'input' && /^(password|hidden)$/i.test(el.getAttribute('type') || '')) {
        open = open.replace(/\svalue=("[^"]*"|'[^']*'|[^\s>]*)/i, ' value="…"');
      }
      return open.length > 400 ? open.slice(0, 400) + '…>' : open;
    }
    function markup(el) {
      var open = openTag(el);
      var inner = clean(el.innerHTML, 300);
      if ((el.innerHTML || '').replace(/\s+/g, ' ').trim().length > 300) inner += '…';
      return inner ? open + inner + '</' + el.localName + '>' : open;
    }
    function styles(el) {
      var c = getComputedStyle(el), out = [];
      function add(name, value, skip) {
        if (value && value !== skip) out.push(name + ': ' + value);
      }
      add('display', c.display);
      add('position', c.position, 'static');
      add('font', c.fontWeight + ' ' + c.fontSize + '/' + c.lineHeight + ' ' +
        c.fontFamily.split(',')[0].trim());
      add('color', c.color);
      add('background-color', c.backgroundColor, 'rgba(0, 0, 0, 0)');
      add('margin', c.margin, '0px');
      add('padding', c.padding, '0px');
      add('border-radius', c.borderRadius, '0px');
      return out.join('; ');
    }
    function round(r) {
      return { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.w), h: Math.round(r.h) };
    }
    // The elements a dragged area covers: the deepest element at each point of a grid.
    function within(r) {
      var found = [], steps = 5;
      for (var j = 0; j < steps; j++) {
        for (var i = 0; i < steps; i++) {
          var el = pick(r.x + r.w * (i + 0.5) / steps, r.y + r.h * (j + 0.5) / steps);
          if (el && found.indexOf(el) < 0) found.push(el);
        }
      }
      var leaves = found.filter(function (el) {
        return !found.some(function (other) { return other !== el && el.contains(other); });
      });
      // The closest element that holds everything the area covers: its classes usually carry
      // the layout (gap, direction) a comment about spacing is really about.
      var holder = leaves.length ? leaves[0].parentElement : null;
      while (holder && !leaves.every(function (el) { return holder.contains(el); })) {
        holder = holder.parentElement;
      }
      return {
        // Something with a place of its own, for the area to move with.
        anchor: leaves.filter(function (el) {
          return el !== document.body && el !== document.documentElement;
        })[0] || null,
        items: leaves.slice(0, 8).map(function (el) {
          return { selector: selector(el), text: textOf(el, 60) };
        }),
        holder: holder
      };
    }
    function placeInput(r) {
      var left = Math.max(4, Math.min(r.x, window.innerWidth - 244));
      var top = r.y + r.h + 6;
      if (top > window.innerHeight - 32) top = Math.max(4, r.y - 34);
      input.style.left = left + 'px';
      input.style.top = top + 'px';
      input.style.display = 'block';
    }
    // The page facts and the description of what was picked, without the comment.
    function describe(p, r) {
      var message = {
        kind: p.kind, url: location.href, frame: 'top',
        title: clean(document.title, 120),
        viewport: { w: window.innerWidth, h: window.innerHeight },
        scroll: { x: Math.round(window.scrollX), y: Math.round(window.scrollY) }
      };
      if (p.kind === 'element') {
        var el = p.anchor.el;
        message.point = { x: Math.round(p.point.x), y: Math.round(p.point.y) };
        message.selector = selector(el);
        message.tag = el.localName;
        message.text = textOf(el, 200);
        message.html = markup(el);
        message.box = round(r);
        message.styles = styles(el);
        if (el.localName === 'iframe' || el.localName === 'frame') {
          message.embedded = clean(el.getAttribute('src'), 200) || 'inline document';
        }
      } else {
        message.rect = { x: r.x, y: r.y, w: r.w, h: r.h };
        var inside = within(r);
        message.contains = inside.items;
        if (inside.holder) {
          message.container = selector(inside.holder);
          message.containerHtml = openTag(inside.holder);
        }
      }
      return message;
    }
    // Open the comment box on a picked element or dragged area. Its description is taken
    // now, so it still holds if the page replaces the target while the user types.
    function begin(kind, el, r, point) {
      var covered = kind === 'area' ? within(r).anchor : el;
      pending = target(kind, covered, r);
      pending.point = point;
      pending.shown = true;
      pending.message = describe(pending, r);
      place(kind === 'area' ? drag : hover, r);
      input.value = '';
      placeInput(r);
      input.focus({ preventScroll: true });
      watch();
    }
    function cancel() {
      pending = null;
      hide(input);
      hide(drag);
      hide(hover);
      watch();
    }
    // The open comment box waits out a visit to another page, keeping what was typed.
    function followPending(here) {
      if (!pending) return '';
      var outline = pending.kind === 'area' ? drag : hover;
      if (pending.url !== here) {
        if (pending.shown) {
          pending.shown = false;
          hide(input);
          hide(outline);
        }
        return 'away';
      }
      var r = locate(pending, here);
      var back = !pending.shown;
      pending.shown = true;
      // With the target gone the box stays where it was, without an outline.
      if (r) {
        place(outline, r);
        placeInput(r);
      } else {
        hide(outline);
        input.style.display = 'block';
      }
      if (back) input.focus({ preventScroll: true });
      return r ? [r.x, r.y, r.w, r.h].join() : '';
    }
    function reposition() {
      var pins = [], here = pageKey(), state = [];
      if (here !== page) {
        page = here;
        changed = true;
      }
      saved.forEach(function (m) {
        var r = locate(m, here);
        if (!r) {
          hide(m.node);
          state.push('');
          return;
        }
        state.push([r.x, r.y, r.w, r.h].join());
        place(m.node, r);
        // Annotations that share a corner get their pins side by side, not stacked.
        // They step right, or left where the viewport's right edge is in the way.
        var at = { x: r.x, y: r.y }, max = window.innerWidth - 11;
        function taken(x) {
          return pins.some(function (p) {
            return Math.abs(p.x - x) < 20 && Math.abs(p.y - at.y) < 20;
          });
        }
        while (taken(at.x) && at.x + 22 <= max) at.x += 22;
        if (taken(at.x)) {
          at.x = r.x;
          while (taken(at.x) && at.x - 22 >= 11) at.x -= 22;
        }
        pins.push(at);
        m.pin.style.left = (at.x - r.x - 11) + 'px';
      });
      state.push(followPending(here));
      changed = false;
      var next = state.join(';');
      // While something is moving, follow it every frame.
      if (next !== drawn) {
        drawn = next;
        schedule();
      }
    }
    function schedule() {
      if (frame || !timer) return;
      frame = requestAnimationFrame(function () {
        frame = 0;
        reposition();
      });
    }
    function mutated() {
      changed = true;
      schedule();
    }
    // Follow the page only while there is something to draw on a visible document.
    function watch() {
      var wanted = (saved.length > 0 || pending !== null) && !document.hidden;
      if (wanted === (timer !== null)) return;
      if (wanted) {
        timer = setInterval(reposition, TICK_MS);
        observer = new MutationObserver(mutated);
        observer.observe(document.documentElement,
          { subtree: true, childList: true, attributes: true, characterData: true });
        changed = true;
        reposition();
      } else {
        clearInterval(timer);
        timer = null;
        observer.disconnect();
        observer = null;
        cancelAnimationFrame(frame);
        frame = 0;
      }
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
      // Describe it as it is now, matching the screenshot, unless the page took it away.
      var live = locate(p, pageKey());
      var message = live ? describe(p, live) : p.message;
      message.id = id;
      message.n = n;
      var node = make('div',
        BOX + 'border:2px ' + (p.kind === 'area' ? 'dashed ' : 'solid ') + BLUE + ';', marks);
      var pin = make('div',
        'position:absolute;left:-11px;top:-11px;width:20px;height:20px;border-radius:50%;' +
        'background:' + BLUE + ';color:#fff;font:bold 11px/20px -apple-system,sans-serif;' +
        'text-align:center;box-shadow:0 1px 3px rgba(0,0,0,0.4);', node);
      var mark = {
        id: id, kind: p.kind, url: p.url, anchor: p.anchor, dx: p.dx, dy: p.dy, page: p.page,
        node: node,
        pin: pin
      };
      label(mark, n);
      saved.push(mark);
      message.comment = comment;
      cancel();
      changed = true;
      reposition();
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
      } else if (!pending || !pending.shown) {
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
        begin('area', null, span(start, { x: e.clientX, y: e.clientY }));
      } else {
        var el = pick(start.x, start.y);
        if (el) begin('element', el, rectOf(el), start);
      }
    }
    function onClick(e) { if (e.isTrusted && !ours(e)) block(e); }
    // The pointer left the page: nothing is under it any more.
    function onOut(e) {
      if (!e.isTrusted || e.relatedTarget || down) return;
      if (!pending || !pending.shown) hide(hover);
    }
    function onPointer(e) { if (e.isTrusted && !ours(e)) e.stopImmediatePropagation(); }
    function onKey(e) {
      if (!e.isTrusted) return;
      if (ours(e)) {
        // Keep typing (the default action) but hide the keys from the page.
        e.stopImmediatePropagation();
        if (e.type !== 'keydown' || e.isComposing) return;
        if (e.key === 'Enter') { e.preventDefault(); save(); }
        else if (e.key === 'Escape') { e.preventDefault(); cancel(); }
      } else if (e.type === 'keydown' && e.key === 'Escape' && pending && pending.shown) {
        block(e);
        cancel();
      }
    }

    var modal = [
      ['mousedown', onDown], ['mousemove', onMove], ['mouseup', onUp],
      ['mouseout', onOut],
      ['click', onClick], ['dblclick', onClick], ['auxclick', onClick], ['contextmenu', onClick],
      ['pointerdown', onPointer], ['pointerup', onPointer], ['pointermove', onPointer],
      ['keydown', onKey], ['keyup', onKey], ['keypress', onKey]
    ];
    // Pins follow the page whether or not the mode is on.
    window.addEventListener('scroll', reposition, true);
    window.addEventListener('resize', reposition, true);
    window.addEventListener('popstate', mutated, true);
    window.addEventListener('hashchange', mutated, true);
    document.addEventListener('visibilitychange', watch);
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
        changed = true;
        reposition();
        watch();
        return saved.length;
      }
    };
    // Only the benchmark driver gets a mouse-less save path.
    if (automation) {
      // Save one annotation: an area, or the element at (x, y).
      api.automate = function (area, x, y, w, h, comment) {
        if (!enabled) return false;
        if (area) {
          begin('area', null, { x: x, y: y, w: w, h: h });
        } else {
          var el = pick(x, y);
          if (!el) return false;
          begin('element', el, rectOf(el), { x: x, y: y });
        }
        input.value = comment;
        save();
        return true;
      };
    }
    return api;
  }
})
