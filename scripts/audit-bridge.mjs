// 一次性侦查脚本：列出渲染层用到的桥接方法，作为 preload shim 的接口清单。
// 用法：node scripts/audit-bridge.mjs
import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..');
const SCAN = ['src/renderer', 'src/i18n', 'src/shared'];
const EXTS = new Set(['.ts', '.tsx', '.vue', '.js', '.mjs']);
const calls = new Map(); // api.foo / ipcRenderer.send / electron.ipcRenderer.sendSync ...
const byFile = new Map(); // file -> Set(chain)

function walk(dir) {
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) walk(p);
    else if (EXTS.has(path.extname(ent.name))) scan(p);
  }
}

function scan(file) {
  const text = fs.readFileSync(file, 'utf8');
  const rel = path.relative(ROOT, file).replaceAll('\\', '/');
  const re = /window\.(api|electron|ipcRenderer)((?:\??\.[A-Za-z_$][\w$]*)+)/g;
  let m;
  while ((m = re.exec(text))) {
    const chain = m[1] + m[2].replaceAll('?.', '.');
    calls.set(chain, (calls.get(chain) || 0) + 1);
    if (!byFile.has(rel)) byFile.set(rel, new Set());
    byFile.get(rel).add(chain);
  }

  // 动态通道：ipcRenderer.send('x') / invoke('x') / on('x') / sendSync('x')
  const chan = /\.(send|invoke|on|sendSync|removeAllListeners)\(\s*['"]([a-zA-Z0-9:_-]+)['"]/g;
  let c;
  while ((c = chan.exec(text))) {
    const key = `channel:${c[1]}(${c[2]})`;
    calls.set(key, (calls.get(key) || 0) + 1);
    if (!byFile.has(rel)) byFile.set(rel, new Set());
    byFile.get(rel).add(key);
  }
}

for (const dir of SCAN) {
  const abs = path.join(ROOT, '.upstream', dir);
  if (fs.existsSync(abs)) walk(abs);
}

const rows = [...calls.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
const out = [];
out.push('## 桥接调用汇总');
out.push('');
out.push('| 调用 | 次数 |');
out.push('| --- | --- |');
for (const [k, v] of rows) out.push(`| \`${k}\` | ${v} |`);
out.push('');
out.push('## 按文件');
out.push('');
for (const [f, set] of [...byFile.entries()].sort()) {
  out.push(`### ${f}`);
  out.push('');
  out.push([...set].sort().map((s) => `- ${s}`).join('\n'));
  out.push('');
}

const report = out.join('\n');
fs.writeFileSync(path.join(ROOT, 'docs/audit-bridge.md'), report, 'utf8');
console.log(`chains=${rows.length} files=${byFile.size}`);