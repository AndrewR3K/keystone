// Shadow-DOM interactive element picker & numbered pin overlay for Browser Comment Mode.
// Runs inside the target webview via CDP `browser_eval` without modifying page CSS or leaking globals.

export interface PickedElement {
  seq?: number
  url: string
  title: string
  selector: string
  tag: string
  id?: string
  classes?: string[]
  label: string
  role?: string
  ariaLabel?: string
  text: string
  html: string
  rect: { x: number; y: number; width: number; height: number }
  viewport?: { width: number; height: number }
  styles: Record<string, string>
}

export interface BrowserCommentItem {
  id: string
  index: number
  tab_id: string
  url: string
  title: string
  selector: string
  tag: string
  label: string
  text: string
  rect: { x: number; y: number; width: number; height: number }
  styles: Record<string, string>
  html: string
  comment: string
  screenshot_path: string
  created_at: number
}

/**
 * Self-contained JS snippet injected via `browser_eval` to activate Comment Mode.
 * Safe to invoke repeatedly (idempotent) and automatically isolates its UI in a Shadow DOM.
 */
export function enableCommentModeScript(): string {
  return `(() => {
    if (window.__ksComment && window.__ksComment.active) {
      window.__ksComment.renderPins();
      return { ok: true, already: true };
    }
    const HOST_ID = '__keystone_comment_host';
    let host = document.getElementById(HOST_ID);
    if (host) host.remove();
    host = document.createElement('div');
    host.id = HOST_ID;
    host.style.cssText = 'position:fixed;inset:0;z-index:2147483647;pointer-events:none;';
    const shadow = host.attachShadow({ mode: 'open' });
    shadow.innerHTML = \`
      <style>
        * { box-sizing: border-box; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; }
        .hover-box {
          position: fixed; display: none; pointer-events: none;
          border: 2px solid #ff671f; background: rgba(255, 103, 31, 0.10);
          border-radius: 4px; transition: all 40ms ease-out;
        }
        .sel-box {
          position: fixed; display: none; pointer-events: none;
          border: 2px solid #ff671f; background: rgba(255, 103, 31, 0.16);
          box-shadow: 0 0 0 3px rgba(255, 103, 31, 0.25);
          border-radius: 4px;
        }
        .badge {
          position: fixed; display: none; pointer-events: none;
          background: #181a1b; color: #f3f1ea; border: 1px solid #ff671f;
          border-radius: 6px; padding: 3px 8px; font-size: 11px; font-weight: 600;
          white-space: nowrap; max-width: 340px; overflow: hidden; text-overflow: ellipsis;
          box-shadow: 0 4px 14px rgba(0,0,0,0.45);
        }
        .badge .dim { color: #a7adb1; font-weight: 500; margin-left: 6px; }
        .pin {
          position: fixed; pointer-events: none;
          min-width: 22px; height: 22px; padding: 0 6px;
          border-radius: 99px; background: #ff671f; color: #151718;
          border: 2px solid #151718; font-size: 11px; font-weight: 800;
          display: inline-flex; align-items: center; justify-content: center;
          box-shadow: 0 2px 10px rgba(0,0,0,0.45);
          transform: translate(-50%, -50%);
        }
        .pin-outline {
          position: fixed; pointer-events: none;
          border: 1.5px dashed rgba(255, 103, 31, 0.75);
          border-radius: 4px;
        }
        .flash {
          position: fixed; pointer-events: none;
          border: 3px solid #ff671f; background: rgba(255, 103, 31, 0.22);
          border-radius: 5px; box-shadow: 0 0 0 5px rgba(255, 103, 31, 0.25);
        }
      </style>
      <div class="pins-layer"></div>
      <div class="sel-box"></div>
      <div class="hover-box"></div>
      <div class="badge"></div>
      <div class="flash-layer"></div>
    \`;
    document.documentElement.appendChild(host);

    const hoverBox = shadow.querySelector('.hover-box');
    const selBox = shadow.querySelector('.sel-box');
    const badge = shadow.querySelector('.badge');
    const pinsLayer = shadow.querySelector('.pins-layer');
    const flashLayer = shadow.querySelector('.flash-layer');

    const prevCursor = document.documentElement.style.cursor;
    document.documentElement.style.cursor = 'crosshair';

    function cssEsc(s) {
      if (window.CSS && CSS.escape) return CSS.escape(s);
      return String(s).replace(/([^a-zA-Z0-9_-])/g, '\\\\$1');
    }

    function shortLabel(el) {
      let lbl = el.tagName.toLowerCase();
      if (el.id) lbl += '#' + el.id;
      else if (el.classList && el.classList.length) {
        const cls = Array.from(el.classList).filter(c => c && c.length < 32).slice(0, 2);
        if (cls.length) lbl += '.' + cls.join('.');
      }
      return lbl;
    }

    function uniqueSelector(el) {
      if (!el || el.nodeType !== 1) return '';
      if (el.id) {
        const idSel = '#' + cssEsc(el.id);
        if (document.querySelectorAll(idSel).length === 1) return idSel;
      }
      for (const attr of ['data-testid', 'data-test', 'data-cy', 'name']) {
        const val = el.getAttribute && el.getAttribute(attr);
        if (val) {
          const s = '[' + attr + '="' + val.replace(/"/g, '\\\\"') + '"]';
          if (document.querySelectorAll(s).length === 1) return s;
        }
      }
      const parts = [];
      let cur = el;
      let depth = 0;
      while (cur && cur.nodeType === 1 && cur !== document.documentElement && depth < 5) {
        let seg = cur.tagName.toLowerCase();
        if (cur.id) {
          parts.unshift('#' + cssEsc(cur.id));
          break;
        }
        const cls = cur.classList ? Array.from(cur.classList).filter(c => c && !/^__|hover|active|focus/.test(c) && c.length < 28).slice(0, 2) : [];
        if (cls.length) seg += '.' + cls.map(cssEsc).join('.');
        const parent = cur.parentElement;
        if (parent) {
          const same = Array.from(parent.children).filter(ch => ch.tagName === cur.tagName);
          if (same.length > 1) seg += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
        }
        parts.unshift(seg);
        const cand = parts.join(' > ');
        try {
          if (document.querySelectorAll(cand).length === 1) return cand;
        } catch {}
        cur = parent;
        depth++;
      }
      return parts.join(' > ');
    }

    function describeEl(el) {
      const r = el.getBoundingClientRect();
      const cs = window.getComputedStyle(el);
      const styles = {
        display: cs.display,
        position: cs.position,
        fontFamily: cs.fontFamily,
        fontSize: cs.fontSize,
        fontWeight: cs.fontWeight,
        color: cs.color,
        backgroundColor: cs.backgroundColor,
        padding: cs.padding,
        margin: cs.margin,
        gap: cs.gap,
        borderRadius: cs.borderRadius,
      };
      const cleanStyles = {};
      for (const [k, v] of Object.entries(styles)) {
        if (v && v !== 'none' && v !== 'normal' && v !== '0px' && v !== 'rgba(0, 0, 0, 0)' && v !== 'static') {
          cleanStyles[k] = v;
        }
      }
      const rawHtml = (el.outerHTML || '').replace(/\\s+/g, ' ').trim();
      const rawText = (el.innerText || el.textContent || el.getAttribute('aria-label') || el.getAttribute('placeholder') || '').replace(/\\s+/g, ' ').trim();
      return {
        url: location.href,
        title: document.title || '',
        selector: uniqueSelector(el),
        tag: el.tagName.toLowerCase(),
        id: el.id || '',
        classes: el.classList ? Array.from(el.classList).slice(0, 8) : [],
        label: shortLabel(el),
        role: el.getAttribute('role') || '',
        ariaLabel: el.getAttribute('aria-label') || '',
        text: rawText.slice(0, 160),
        html: rawHtml.slice(0, 360),
        rect: { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) },
        viewport: { width: window.innerWidth, height: window.innerHeight },
        styles: cleanStyles,
      };
    }

    function realTarget(x, y) {
      const el = document.elementFromPoint(x, y);
      if (!el || el === host || el === document.documentElement || el === document.body) return null;
      return el;
    }

    function placeBox(box, r) {
      box.style.display = 'block';
      box.style.left = r.left + 'px';
      box.style.top = r.top + 'px';
      box.style.width = Math.max(2, r.width) + 'px';
      box.style.height = Math.max(2, r.height) + 'px';
    }

    const state = {
      active: true,
      seq: (window.__ksComment && window.__ksComment.seq) || 0,
      picked: null,
      selectedEl: null,
      pins: (window.__ksComment && window.__ksComment.pins) || [],
      renderPins() {
        pinsLayer.innerHTML = '';
        for (const p of state.pins) {
          let r = null;
          if (p.selector) {
            try {
              const el = document.querySelector(p.selector);
              if (el) r = el.getBoundingClientRect();
            } catch {}
          }
          if (r && (r.width > 0 || r.height > 0)) {
            const out = document.createElement('div');
            out.className = 'pin-outline';
            out.style.left = r.left + 'px';
            out.style.top = r.top + 'px';
            out.style.width = r.width + 'px';
            out.style.height = r.height + 'px';
            pinsLayer.appendChild(out);
            const pin = document.createElement('div');
            pin.className = 'pin';
            pin.textContent = String(p.index);
            pin.style.left = Math.min(window.innerWidth - 14, Math.max(14, r.right)) + 'px';
            pin.style.top = Math.min(window.innerHeight - 14, Math.max(14, r.top)) + 'px';
            pinsLayer.appendChild(pin);
          }
        }
        if (state.selectedEl && document.contains(state.selectedEl)) {
          placeBox(selBox, state.selectedEl.getBoundingClientRect());
        } else {
          selBox.style.display = 'none';
        }
      },
      setPins(list) {
        state.pins = Array.isArray(list) ? list : [];
        state.renderPins();
      },
      clearSelection() {
        state.selectedEl = null;
        selBox.style.display = 'none';
      },
      flash(selector) {
        flashLayer.innerHTML = '';
        try {
          const el = document.querySelector(selector);
          if (!el) return false;
          el.scrollIntoView({ behavior: 'smooth', block: 'center', inline: 'nearest' });
          setTimeout(() => {
            const r = el.getBoundingClientRect();
            const f = document.createElement('div');
            f.className = 'flash';
            placeBox(f, r);
            flashLayer.appendChild(f);
            setTimeout(() => { flashLayer.innerHTML = ''; }, 1100);
          }, 180);
          return true;
        } catch { return false; }
      },
      destroy() {
        state.active = false;
        window.removeEventListener('mousemove', onMove, true);
        window.removeEventListener('mousedown', onDown, true);
        window.removeEventListener('pointerdown', onDown, true);
        window.removeEventListener('click', onClick, true);
        window.removeEventListener('scroll', onScroll, true);
        window.removeEventListener('resize', onScroll, true);
        document.documentElement.style.cursor = prevCursor || '';
        host.remove();
      },
    };

    function onMove(e) {
      const el = realTarget(e.clientX, e.clientY);
      if (!el) {
        hoverBox.style.display = 'none';
        badge.style.display = 'none';
        return;
      }
      const r = el.getBoundingClientRect();
      placeBox(hoverBox, r);
      badge.innerHTML = shortLabel(el) + '<span class="dim">' + Math.round(r.width) + '×' + Math.round(r.height) + '</span>';
      badge.style.display = 'block';
      const by = r.top > 30 ? r.top - 26 : Math.min(window.innerHeight - 28, r.bottom + 6);
      const bx = Math.max(6, Math.min(window.innerWidth - 220, r.left));
      badge.style.left = bx + 'px';
      badge.style.top = by + 'px';
    }

    function onDown(e) {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
    }

    function onClick(e) {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
      const el = realTarget(e.clientX, e.clientY);
      if (!el) return;
      state.selectedEl = el;
      placeBox(selBox, el.getBoundingClientRect());
      const info = describeEl(el);
      state.seq += 1;
      info.seq = state.seq;
      state.picked = info;
    }

    function onScroll() {
      state.renderPins();
    }

    window.addEventListener('mousemove', onMove, true);
    window.addEventListener('mousedown', onDown, true);
    window.addEventListener('pointerdown', onDown, true);
    window.addEventListener('click', onClick, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onScroll, true);
    window.__ksComment = state;
    state.renderPins();
    return { ok: true, injected: true };
  })()`
}

export function pollPickedCommentScript(): string {
  return `(() => {
    const c = window.__ksComment;
    if (!c || !c.active) return { alive: false };
    const picked = c.picked;
    if (picked) {
      c.picked = null;
      return { alive: true, picked };
    }
    return { alive: true, picked: null };
  })()`
}

export function syncPinsScript(pins: { index: number; selector: string }[]): string {
  return `(() => {
    if (window.__ksComment && window.__ksComment.setPins) {
      window.__ksComment.setPins(${JSON.stringify(pins)});
      return true;
    }
    return false;
  })()`
}

export function clearSelectionScript(): string {
  return `(() => { if (window.__ksComment && window.__ksComment.clearSelection) window.__ksComment.clearSelection(); })()`
}

export function flashSelectorScript(selector: string): string {
  return `(() => { return !!(window.__ksComment && window.__ksComment.flash && window.__ksComment.flash(${JSON.stringify(selector)})); })()`
}

export function disableCommentModeScript(): string {
  return `(() => { if (window.__ksComment && window.__ksComment.destroy) window.__ksComment.destroy(); return true; })()`
}

/** Format one or more pinned UI comments into crisp, token-efficient markdown context for the AI agent. */
export function formatCommentsForAgent(items: BrowserCommentItem[], pageUrl?: string): string {
  if (!items.length) return ''
  const url = pageUrl || items[0].url
  const lines: string[] = [
    items.length === 1
      ? `UI feedback on ${url}:`
      : `UI feedback (${items.length} annotated elements) on ${url}:`,
    '',
  ]
  for (const it of items) {
    const dim = it.rect ? `${it.rect.width}×${it.rect.height} at (${it.rect.x}, ${it.rect.y})` : ''
    lines.push(`### #${it.index} \`${it.label}\` (${dim})`)
    lines.push(`- **Comment:** ${it.comment}`)
    lines.push(`- **Selector:** \`${it.selector}\``)
    if (it.text) lines.push(`- **Visible text:** "${it.text}"`)
    const styleEntries = Object.entries(it.styles || {})
      .slice(0, 8)
      .map(([k, v]) => `${k}: ${v}`)
    if (styleEntries.length) lines.push(`- **Computed styles:** ${styleEntries.join('; ')}`)
    if (it.html) lines.push(`- **HTML:** \`${it.html.slice(0, 220)}\``)
    if (it.screenshot_path) lines.push(`- **Screenshot:** \`${it.screenshot_path}\``)
    lines.push('')
  }
  return lines.join('\n').trim()
}
