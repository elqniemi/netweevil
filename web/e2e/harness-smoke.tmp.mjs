import { chromium } from '@playwright/test';
const url = process.argv[2] ?? 'http://localhost:5183/';
const b = await chromium.launch();
const page = await b.newPage();
page.on('console', (m) => console.log('[page]', m.text().slice(0, 300)));
page.on('pageerror', (e) => console.log('[pageerror]', e.message));
await page.goto(url);
await page.evaluate(() => { const i = document.createElement('input'); i.type = 'file'; i.id = 'f'; document.body.append(i); });
await page.setInputFiles('#f', '/home/elmeri/netweevil/datasets/groningen-latest.osm.pbf');
const out = await page.evaluate(async () => {
  const { engine } = window.netweevil; const log = window.__log = []; const t0 = performance.now(); const el = () => Math.round(performance.now() - t0);
  const file = document.getElementById('f').files[0];
  await engine.mount('groningen.osm.pbf', file);
  let ws = await engine.call('GET', '/v1/workspace'); log.push(['workspace', el(), ws.data.datasets.length, ws.data.uploads]);
  if (!ws.data.datasets.some((d) => d.dataset_id === 'groningen')) {
    let peak = 0; let last = '';
    const job = await engine.runJob('/v1/workspace/datasets/import', { sources: ['groningen.osm.pbf'], name: 'groningen' }, 1.5e9, { onProgress: (p) => { peak = Math.max(peak, p.memoryBytes); if (p.stage !== last) { last = p.stage; log.push([el(), p.stage, Math.round(p.memoryBytes / 1e6)]); } } });
    log.push(['import', el(), job.state, job.result, 'peakMB', Math.round(Math.max(peak, job.peak_memory_bytes) / 1e6)]);
  }
  const templates = await engine.call('GET', '/v1/workspace/profile-templates'); log.push(['templates', templates.data.map((t) => t.template_id)]);
  ws = await engine.call('GET', '/v1/workspace');
  let profile = ws.data.profiles[0]?.file_name;
  if (!profile) { const car = templates.data.find((t) => t.mode === 'car') ?? templates.data[0]; const r = await engine.call('POST', '/v1/workspace/profiles', { yaml: car.yaml }); profile = r.data.file_name ?? r.data.path; log.push(['profile', r.data]); }
  const a0 = el();
  const act = await engine.activate({ dataset_id: 'groningen', default_profile: profile, profiles: [], transit_feeds: [] }, (p) => log.push([el(), p.message.slice(0, 80)]));
  log.push(['activate', el() - a0, act, engine.status()]);
  const svc = await engine.call('GET', '/v1/service'); log.push(['service', svc.data.default_profile_id]);
  const body = { request: { route_id: 'r', origin: { id: 'a', lon: 6.5665, lat: 53.2194 }, destination: { id: 'b', lon: 6.7, lat: 53.3 } } };
  for (let i = 0; i < 3; i++) { const r = await engine.call('POST', '/v1/route', body); log.push(['route', r.status, Math.round(r.engineMs * 10) / 10, r.totalMs.toFixed(1), JSON.stringify(r.data).slice(0, 200)]); }
  return log;
}).catch(async (e) => [...(await page.evaluate(() => window.__log)), 'ERR ' + e.message]);
for (const l of out) console.log(JSON.stringify(l));
await b.close();
