(() => {
  'use strict';
  const type = 'caudra:page';
  const version = 1;
  const post = (kind, fields) => parent.postMessage({ type, version, kind, ...fields }, '*');
  const hosts = new Set();
  let remote = 0;
  let fetch = 0;
  document.addEventListener('securitypolicyviolation', event => {
    if (event.effectiveDirective === 'connect-src') fetch++;
    else if (/^https?:\/\//i.test(event.blockedURI)) {
      remote++;
      if (hosts.size < 20) hosts.add(new URL(event.blockedURI).host);
    } else return;
    post('blocked', { remote, hosts: [...hosts], fetch });
  });

  const prefix = location.pathname.match(/^\/f\/[^/]+\/worktrees\/[^/]+\/page\/[^/]+\/[^/]+\//)?.[0];
  if (!prefix) return;
  const path = url => decodeURIComponent(url.pathname.slice(prefix.length));
  const clamp = n => Math.max(0, Math.min(1, n));
  const scrollHeight = () => (document.scrollingElement || document.documentElement).scrollHeight;
  const range = () => Math.max(0, scrollHeight() - innerHeight);
  const throttle = fn => {
    let pending = false;
    return () => {
      if (pending) return;
      pending = true;
      requestAnimationFrame(() => { pending = false; fn(); });
    };
  };
  const height = throttle(() => post('height', { height: scrollHeight() }));
  document.addEventListener('DOMContentLoaded', () => {
    post('ready', { path: path(location) });
    const observer = new ResizeObserver(height);
    observer.observe(document.documentElement);
    if (document.body) observer.observe(document.body);
    height();
  });
  addEventListener('load', height);
  addEventListener('scroll', throttle(() => post('scroll', {
    fraction: clamp(scrollY / (range() || 1)), x: scrollX, y: scrollY,
  })), { passive: true });
  let files = null;
  addEventListener('message', ({ source, data }) => {
    if (parent === window || source !== parent || data?.type !== type || data.version !== version) return;
    if (data.kind === 'embed' && typeof data.files === 'boolean') files = data.files;
    if (data.kind === 'scroll-to' && Number.isFinite(data.fraction)) scrollTo(scrollX, clamp(data.fraction) * range());
    if (data.kind === 'restore' && Number.isFinite(data.x) && Number.isFinite(data.y)) scrollTo(data.x, data.y);
  });
  const followLink = event => {
    if (files === null) return;
    const link = event.target.closest?.('a[href]');
    if (!link || link.getAttribute('href').startsWith('#')) return;
    const url = new URL(link.href, location.href);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return;
    if (url.origin !== location.origin || !url.pathname.startsWith(prefix)) {
      event.preventDefault();
      post('external', { url: url.href });
    } else if (files && !/\.html?$/i.test(path(url))) {
      event.preventDefault();
      post('open', { path: path(url), fragment: url.hash.slice(1) || null });
    }
  };
  document.addEventListener('click', followLink, true);
  document.addEventListener('auxclick', event => { if (event.button === 1) followLink(event); }, true);
})();
