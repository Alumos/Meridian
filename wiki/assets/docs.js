(() => {
  const doc = document.querySelector('.doc');
  const sections = [...doc.querySelectorAll(':scope > section')];
  const navLinks = [...document.querySelectorAll('.sidebar .nav-group a')];
  const order = navLinks.map((a) => a.getAttribute('href').slice(1));

  /* ---------- routing: one page (section) at a time ---------- */
  function pageOf(id) {
    if (!id) return 'home';
    const el = document.getElementById(id);
    if (!el) return 'home';
    const sec = el.closest('.doc > section');
    return sec ? sec.id : 'home';
  }

  function buildPager(sec) {
    sec.querySelector('.pager')?.remove();
    const i = order.indexOf(sec.id);
    if (i < 0) return;
    const prev = order[i - 1];
    const next = order[i + 1];
    if (!prev && !next) return;
    const title = (id) => document.getElementById(id)?.dataset.title || '';
    const pager = document.createElement('nav');
    pager.className = 'pager';
    pager.innerHTML =
      (prev ? `<a href="#${prev}"><span>上一篇</span>${title(prev)}</a>` : '<i style="flex:1"></i>') +
      (next ? `<a class="next" href="#${next}"><span>下一篇</span>${title(next)}</a>` : '<i style="flex:1"></i>');
    sec.appendChild(pager);
  }

  function route() {
    const id = decodeURIComponent(location.hash.slice(1));
    const page = pageOf(id);
    sections.forEach((s) => s.classList.toggle('shown', s.id === page));
    navLinks.forEach((a) => a.classList.toggle('active', a.getAttribute('href') === `#${page}`));
    const sec = document.getElementById(page);
    buildPager(sec);
    document.title = page === 'home' ? 'Meridian 使用文档' : `${sec.dataset.title} · Meridian 使用文档`;
    document.body.classList.remove('nav-open');
    if (id && id !== page) {
      requestAnimationFrame(() => document.getElementById(id)?.scrollIntoView());
    } else {
      requestAnimationFrame(() => window.scrollTo(0, 0));
    }
  }
  window.addEventListener('hashchange', route);
  route();

  document.querySelector('.menu-btn')?.addEventListener('click', () => document.body.classList.toggle('nav-open'));

  /* ---------- search ---------- */
  const dialog = document.querySelector('.search-dialog');
  const input = dialog.querySelector('input');
  const list = dialog.querySelector('.search-results');
  const index = [];
  sections.forEach((sec) => {
    if (sec.id === 'home') return;
    const pageTitle = sec.dataset.title;
    let current = { id: sec.id, title: pageTitle, page: pageTitle, text: '' };
    index.push(current);
    sec.querySelectorAll('h2, h3, p, li, td').forEach((el) => {
      if ((el.tagName === 'H2' || el.tagName === 'H3') && el.id) {
        current = { id: el.id, title: el.textContent.trim(), page: pageTitle, text: '' };
        index.push(current);
      } else {
        current.text += ` ${el.textContent}`;
      }
    });
  });

  let sel = 0;
  function render() {
    const q = input.value.trim().toLowerCase();
    const terms = q.split(/\s+/).filter(Boolean);
    const hits = !terms.length
      ? index.filter((x) => sections.some((s) => s.id === x.id))
      : index
          .map((x) => {
            const t = x.title.toLowerCase();
            const body = x.text.toLowerCase();
            if (!terms.every((w) => t.includes(w) || body.includes(w) || x.page.toLowerCase().includes(w))) return null;
            const score = terms.reduce((n, w) => n + (t.includes(w) ? 10 : 0) + (body.includes(w) ? 1 : 0), 0);
            return { x, score };
          })
          .filter(Boolean)
          .sort((a, b) => b.score - a.score)
          .map((h) => h.x);
    sel = 0;
    list.innerHTML = hits.length
      ? hits
          .slice(0, 30)
          .map(
            (h, i) =>
              `<li><a href="#${h.id}" class="${i === 0 ? 'sel' : ''}">${h.title}${
                h.title !== h.page ? `<small>${h.page}</small>` : ''
              }</a></li>`,
          )
          .join('')
      : '<li class="empty">没有找到相关内容</li>';
  }
  function open() {
    input.value = '';
    render();
    dialog.showModal();
    input.focus();
  }
  document.querySelectorAll('[data-search]').forEach((b) => b.addEventListener('click', open));
  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      dialog.open ? dialog.close() : open();
    } else if (e.key === '/' && !dialog.open && !/INPUT|SELECT|TEXTAREA/.test(document.activeElement.tagName)) {
      e.preventDefault();
      open();
    }
  });
  input.addEventListener('input', render);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      dialog.close();
      return;
    }
    const items = [...list.querySelectorAll('a')];
    if (!items.length) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      items[sel].classList.remove('sel');
      sel = (sel + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length;
      items[sel].classList.add('sel');
      items[sel].scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Enter') {
      e.preventDefault();
      items[sel].click();
    }
  });
  list.addEventListener('click', (e) => {
    if (e.target.closest('a')) dialog.close();
  });
  dialog.addEventListener('click', (e) => {
    if (e.target === dialog) dialog.close();
  });

  /* ---------- compose generator ---------- */
  const form = document.querySelector('.gen-form');
  if (!form) return;
  const out = document.querySelector('#gen-output code');
  const f = (name) => form.elements[name];
  const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const m = (v) => `<mark>${esc(v)}</mark>`;
  const randomPassword = () =>
    [...crypto.getRandomValues(new Uint8Array(16))].map((b) => b.toString(16).padStart(2, '0')).join('');
  f('dbpass').value = randomPassword();
  const updaterToken = randomPassword();
  form.querySelector('[data-regen]').addEventListener('click', () => {
    f('dbpass').value = randomPassword();
    renderCompose();
  });

  function renderCompose() {
    const v = (n, d) => (f(n).value.trim() || d);
    const tag = v('tag', 'latest');
    const port = v('port', '8080');
    const tz = v('tz', 'Asia/Shanghai');
    const puid = v('puid', '1000');
    const pgid = v('pgid', '1000');
    const gpu = v('gpu', '');
    const updater = f('updater').checked;
    const pass = v('dbpass', 'change-me').replace(/[^A-Za-z0-9]/g, '');
    const dirs = {
      config: v('dir_config', './data/config'),
      cache: v('dir_cache', './data/cache'),
      pg: v('dir_pg', './data/postgres'),
      strm: v('dir_strm', './strm'),
      media: v('dir_media', './media'),
    };
    const lines = [
      `name: meridian`,
      ``,
      `services:`,
      `  meridian:`,
      `    image: alumos0804/meridian:${m(tag)}`,
      `    restart: unless-stopped`,
      `    depends_on:`,
      `      postgres:`,
      `        condition: service_healthy`,
      `    ports:`,
      `      - "${m(port)}:8080"`,
      `    environment:`,
      `      PUID: ${m(puid)}`,
      `      PGID: ${m(pgid)}`,
      `      TZ: ${m(tz)}`,
      `      DATABASE_URL: postgres://meridian:${m(pass)}@postgres:5432/meridian`,
      ...(tag === 'latest' ? [] : [`      MERIDIAN_IMAGE: alumos0804/meridian:${m(tag)}`]),
      ...(updater
        ? [`      MERIDIAN_UPDATER_URL: http://updater:8080`, `      MERIDIAN_UPDATER_TOKEN: ${updaterToken}`]
        : []),
      `    volumes:`,
      `      - ${m(dirs.config)}:/app/data`,
      `      - ${m(dirs.cache)}:/app/cache`,
      `      - ${m(dirs.strm)}:/strm`,
      `      - ${m(dirs.media)}:/media`,
      ...(gpu ? [`    devices:`, `      - ${m(`${gpu}:${gpu}`)}`] : []),
      ...(updater ? [`    labels:`, `      com.centurylinklabs.watchtower.enable: "true"`] : []),
      ``,
      `  postgres:`,
      `    image: postgres:18-alpine`,
      `    restart: unless-stopped`,
      `    environment:`,
      `      POSTGRES_USER: meridian`,
      `      POSTGRES_PASSWORD: ${m(pass)}`,
      `    volumes:`,
      `      - ${m(dirs.pg)}:/var/lib/postgresql`,
      `    healthcheck:`,
      `      test: pg_isready -U meridian`,
      `      interval: 5s`,
      ...(updater
        ? [
            ``,
            `  updater:`,
            `    image: nickfedor/watchtower:1.24`,
            `    restart: unless-stopped`,
            `    environment:`,
            `      WATCHTOWER_HTTP_API_ENDPOINTS: update`,
            `      WATCHTOWER_HTTP_API_TOKEN: ${updaterToken}`,
            `      WATCHTOWER_LABEL_ENABLE: "true"`,
            `      WATCHTOWER_CLEANUP: "true"`,
            `    volumes:`,
            `      - /var/run/docker.sock:/var/run/docker.sock`,
          ]
        : []),
    ];
    out.innerHTML = lines.join('\n');
  }
  form.addEventListener('input', renderCompose);
  renderCompose();
})();
