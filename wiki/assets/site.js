(() => {
  const KEY = 'meridian-wiki-theme';
  const root = document.documentElement;

  document.querySelectorAll('[data-theme-toggle]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const next = root.dataset.theme === 'dark' ? 'light' : 'dark';
      root.dataset.theme = next;
      localStorage.setItem(KEY, next);
    });
  });

  const textOf = (target) => {
    if (target.dataset.copyText) return target.dataset.copyText;
    const src = target.closest('.cmd, pre.block');
    if (!src) return '';
    const node = src.querySelector('code') || src;
    return node.innerText.replace(/\n?复制\s*$/, '').trim();
  };

  document.addEventListener('click', async (e) => {
    const btn = e.target.closest('.copy');
    if (!btn) return;
    const text = textOf(btn);
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
    }
    btn.classList.add('done');
    btn.textContent = '已复制';
    setTimeout(() => {
      btn.classList.remove('done');
      btn.textContent = '复制';
    }, 1600);
  });
})();
