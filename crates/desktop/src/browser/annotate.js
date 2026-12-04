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
        items: leaves.slice(0, 8).map(function (el) {
          return { selector: selector(el), text: textOf(el, 60) };
        }),
        holder: holder
      };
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
      var pins = [];
      saved.forEach(function (m) {
        var r = m.el && m.el.isConnected ? rectOf(m.el) : {
          x: m.page.x - window.scrollX, y: m.page.y - window.scrollY, w: m.page.w, h: m.page.h
        };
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
        title: clean(document.title, 120),
        viewport: { w: window.innerWidth, h: window.innerHeight },
        scroll: { x: Math.round(window.scrollX), y: Math.round(window.scrollY) }
      };
      if (p.kind === 'element') {
        message.point = { x: Math.round(p.point.x), y: Math.round(p.point.y) };
        message.selector = selector(p.el);
        message.tag = p.el.localName;
        message.text = textOf(p.el, 200);
        message.html = markup(p.el);
        message.box = round(p.rect);
        message.styles = styles(p.el);
        if (p.el.localName === 'iframe' || p.el.localName === 'frame') {
          message.embedded = clean(p.el.getAttribute('src'), 200) || 'inline document';
        }
      } else {
        message.rect = { x: p.rect.x, y: p.rect.y, w: p.rect.w, h: p.rect.h };
        var inside = within(p.rect);
        message.contains = inside.items;
        if (inside.holder) {
          message.container = selector(inside.holder);
          message.containerHtml = openTag(inside.holder);
        }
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
    // The pointer left the page: nothing is under it any more.
    function onOut(e) { if (e.isTrusted && !e.relatedTarget && !pending && !down) hide(hover); }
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
      ['mouseout', onOut],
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
        reposition();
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
