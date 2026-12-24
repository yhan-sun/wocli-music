// Only this public repository is reachable; never forward client credentials.
const REPO = 'yhan-sun/wocli-music';
const PLATFORMS = ['windows-x86_64', 'macos-arm64', 'macos-x86_64', 'linux-x86_64'];
const VERSION = 'v[0-9]+\\.[0-9]+\\.[0-9]+';
const ASSET = new RegExp(`^/releases/download/(${VERSION})/(SHA256SUMS|wocli-music-([0-9]+\\.[0-9]+\\.[0-9]+)-(windows-x86_64|macos-arm64|macos-x86_64|linux-x86_64)(-sources)?\\.(zip|tar\\.gz))$`);
const ORIGINS = new Set(['github.com', 'api.github.com', 'release-assets.githubusercontent.com', 'objects.githubusercontent.com']);
// Last-resort version compiled into the Worker. Upstream is always preferred
// so new releases propagate automatically; this keeps cold edges updatable
// even when every GitHub egress path is temporarily failing.
const BUILTIN_TAG = 'v0.4.19';
// Versioned internal keys let a deployment replace an older cached response
// without waiting for its previous edge TTL.
const LATEST_FRESH = 'https://wocli.yhan.fun/api/releases/latest?cache=v4';
// Internal cache key only. The public route remains exactly /api/releases/latest.
const LATEST_STALE = 'https://wocli.yhan.fun/__cache/latest-stale-v4';

function reply(body, status = 200, type = 'text/plain; charset=utf-8', ttl = 0) {
  return new Response(body, {status, headers: {'Content-Type': type, 'Cache-Control': ttl ? `public, max-age=${ttl}` : 'no-store', 'X-Content-Type-Options': 'nosniff'}});
}
function uncacheable(response, extra = {}) {
  const headers = new Headers(response.headers);
  headers.set('Cache-Control', 'no-store');
  for (const [name, value] of Object.entries(extra)) headers.set(name, value);
  return new Response(response.body, {status: response.status, statusText: response.statusText, headers});
}

function home() {
  return reply(`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>wocli-music 下载</title><main><h1>wocli-music 下载与更新</h1><p>官方发行版 · Cloudflare 分发</p><ul>${PLATFORMS.map(p => `<li><a href="/download/${p}">${p}</a> · <a href="/download/${p}?sources=1">对应源码</a></li>`).join('')}</ul><h2>Windows PowerShell</h2><pre>irm https://wocli.yhan.fun/install.ps1 | iex</pre><h2>macOS / Linux</h2><pre>curl -fsSL https://wocli.yhan.fun/install.sh | bash</pre><h2>更新</h2><p>新版客户端运行 <code>wocli update</code>。旧版若无法连接 GitHub，可重新运行上方安装命令。</p><p><a href="/api/releases/latest">最新版本与校验文件</a> · <a href="https://github.com/${REPO}">项目源码</a></p></main></html>`, 200, 'text/html; charset=utf-8', 300);
}

async function upstream(url, timeoutMs = 60000) {
  // Follow GitHub's signed asset redirects on the server, never in the client.
  for (let n = 0; n < 6; n++) {
    if (url.protocol !== 'https:' || !ORIGINS.has(url.hostname)) throw new Error('Invalid origin');
    const result = await fetch(url.href, {
      redirect: 'manual', headers: {'User-Agent': 'wocli-distribution', 'Accept': url.hostname === 'api.github.com' ? 'application/vnd.github+json' : '*/*'},
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (![301, 302, 303, 307, 308].includes(result.status)) return result;
    const location = result.headers.get('location');
    await result.body?.cancel();
    if (!location) throw new Error('Missing redirect');
    url = new URL(location, url);
  }
  throw new Error('Too many redirects');
}

async function cached(path, ctx, origin, ttl, transform) {
  // Fixed host/path cache key prevents query-string cache fragmentation.
  const key = new Request(`https://wocli.yhan.fun${path}`);
  const cache = globalThis.caches?.default;
  const hit = await cache?.match(key);
  if (hit) return hit;
  const source = await upstream(new URL(origin));
  if (!source.ok) {
    await source.body?.cancel();
    const error = reply(source.status === 404 ? 'Release or asset not found\n' : 'Release origin unavailable; retry later\n', source.status === 404 ? 404 : 502);
    error.headers.set('X-Wocli-Origin-Status', String(source.status));
    return error;
  }
  let result;
  if (transform) result = await transform(source);
  else {
    const headers = new Headers({'Cache-Control': `public, max-age=${ttl}`, 'X-Content-Type-Options': 'nosniff'});
    for (const header of ['content-type', 'content-length', 'content-disposition', 'etag', 'last-modified']) {
      if (source.headers.has(header)) headers.set(header, source.headers.get(header));
    }
    result = new Response(source.body, {headers});
  }
  if (cache && result.status === 200) ctx.waitUntil(cache.put(key, result.clone()).catch(() => {}));
  return result;
}

function latestReply(tag, assets, publishedAt) {
  return reply(JSON.stringify({
    tag_name: tag, draft: false, prerelease: false,
    ...(publishedAt ? {published_at: publishedAt} : {}),
    html_url: 'https://wocli.yhan.fun/', assets,
  }, null, 2), 200, 'application/json; charset=utf-8', 600);
}
function deterministicRelease(tag) {
  const names = ['SHA256SUMS', ...PLATFORMS.flatMap(platform => ['', '-sources'].map(suffix => `wocli-music-${tag.slice(1)}-${platform}${suffix}.${platform.startsWith('windows') ? 'zip' : 'tar.gz'}`))];
  return latestReply(tag, names.map(name => ({name, browser_download_url: `https://wocli.yhan.fun/releases/download/${tag}/${name}`})));
}

async function latestFromRedirect() {
  // github.com/releases/latest is not subject to the public API's shared
  // 60-requests/hour IP quota. CI guarantees these nine asset names.
  for (let attempt = 0; attempt < 3; attempt++) {
    if (attempt) await new Promise(resolve => setTimeout(resolve, attempt * 150));
    try {
      const redirect = await fetch(`https://github.com/${REPO}/releases/latest`, {
        redirect: 'manual', headers: {'User-Agent': 'wocli-distribution'}, signal: AbortSignal.timeout(5000),
      });
      const location = redirect.headers.get('location');
      await redirect.body?.cancel();
      if (![301,302,303,307,308].includes(redirect.status) || !location) continue;
      const target = new URL(location, `https://github.com/${REPO}/releases/latest`);
      const tag = target.pathname.split('/').pop();
      if (target.origin !== 'https://github.com' || target.pathname !== `/${REPO}/releases/tag/${tag}` || !new RegExp(`^${VERSION}$`).test(tag)) continue;
      return deterministicRelease(tag);
    } catch { /* retry another independent upstream connection */ }
  }
  return null;
}

async function latestFromApi() {
  for (let attempt = 0; attempt < 2; attempt++) {
    if (attempt) await new Promise(resolve => setTimeout(resolve, attempt * 150));
    try {
      const source = await upstream(new URL(`https://api.github.com/repos/${REPO}/releases/latest`), 8000);
      if (!source.ok) { await source.body?.cancel(); continue; }
      const data = await source.json();
      if (!new RegExp(`^${VERSION}$`).test(data.tag_name) || data.draft || data.prerelease || !Array.isArray(data.assets)) continue;
      const assets = data.assets.filter(a => ASSET.test(`/releases/download/${data.tag_name}/${a.name}`)).map(a => ({name: a.name, size: a.size, browser_download_url: `https://wocli.yhan.fun/releases/download/${data.tag_name}/${a.name}`}));
      return latestReply(data.tag_name, assets, data.published_at);
    } catch { /* fall through to the other upstream */ }
  }
  return null;
}

async function latest(ctx) {
  const cache = globalThis.caches?.default;
  const freshKey = new Request(LATEST_FRESH);
  const hit = await cache?.match(freshKey);
  if (hit) {
    // Cloudflare's custom-domain Browser Cache TTL can extend a cached JSON
    // response to four hours. Keep the Worker cache authoritative and tell
    // downstream caches not to retain a separate copy.
    return uncacheable(hit);
  }
  let result = await latestFromRedirect();
  if (!result) result = await latestFromApi();
  if (!result) {
    // Keep a 24-hour last-known-good copy behind the 10-minute fresh entry.
    // A transient GitHub outage therefore never turns a previously verified
    // stable release into a 502 for updaters and installers.
    const stale = await cache?.match(new Request(LATEST_STALE));
    if (stale) {
      return uncacheable(stale, {'X-Wocli-Cache': 'stale'});
    }
    result = deterministicRelease(BUILTIN_TAG);
    result.headers.set('X-Wocli-Cache', 'builtin');
    return result;
  }
  if (cache) {
    const freshForCache = result.clone();
    const staleForCache = result.clone();
    staleForCache.headers.set('Cache-Control', 'public, max-age=86400');
    ctx.waitUntil((async () => {
      await cache.put(freshKey, freshForCache);
      await cache.put(new Request(LATEST_STALE), staleForCache);
    })().catch(() => {}));
  }
  // The 600-second lifetime belongs to the Worker's internal cache only.
  // Preventing a second CDN cache layer preserves the documented update SLA.
  result.headers.set('Cache-Control', 'no-store');
  return result;
}

export default {
  async fetch(request, env, ctx) {
    if (!['GET', 'HEAD'].includes(request.method)) {
      const response = reply('Method not allowed\n', 405); response.headers.set('Allow', 'GET, HEAD'); return response;
    }
    const url = new URL(request.url);
    let response;
    try {
      if (url.pathname === '/') response = home();
      else if (url.pathname === '/install.sh' || url.pathname === '/install.ps1') {
        const script = env.INSTALLERS?.[url.pathname];
        response = script ? reply(script.replace(/^\uFEFF/, ''), 200, 'text/plain; charset=utf-8') : reply('Installer not bundled\n', 503);
      } else if (url.pathname === '/api/releases/latest') response = await latest(ctx);
      else if (url.pathname.startsWith('/download/') && PLATFORMS.includes(url.pathname.slice(10))) {
        const metadata = await latest(ctx);
        if (!metadata.ok) response = metadata;
        else {
          const release = await metadata.json();
          const platform = url.pathname.slice(10);
          const name = `wocli-music-${release.tag_name.slice(1)}-${platform}${url.searchParams.get('sources') === '1' ? '-sources' : ''}.${platform.startsWith('windows') ? 'zip' : 'tar.gz'}`;
          const asset = release.assets.find(a => a.name === name);
          response = asset ? new Response(null, {status: 302, headers: {Location: `/releases/download/${release.tag_name}/${name}`, 'Cache-Control': 'no-store'}}) : reply('Asset not found\n', 404);
        }
      } else {
        const match = ASSET.exec(url.pathname);
        if (!match || (match[3] && match[1] !== `v${match[3]}`) || (match[4] && (match[4].startsWith('windows') !== (match[6] === 'zip')))) response = reply('Not found\n', 404);
        else response = await cached(url.pathname, ctx, `https://github.com/${REPO}${url.pathname}`, 86400);
      }
    } catch { response = reply('Distribution unavailable; retry later\n', 502); }
    // HEAD must not poison the GET cache with an empty response.
    return request.method === 'HEAD' ? new Response(null, {status: response.status, headers: response.headers}) : response;
  },
};
