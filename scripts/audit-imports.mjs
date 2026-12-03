// 一次性侦查脚本：统计渲染层用到哪些第三方包，以及 electron 耦合点分布。
// 用法：node scripts/audit-imports.mjs
import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..');
const SCAN = ['src/renderer', 'src/i18n', 'src/shared'];

const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, '.upstream/package.json'), 'utf8'));
const declared = new Set([
  ...Object.keys(pkg.dependencies || {}),
  ...Object.keys(pkg.devDependencies || {}),
  ...Object.keys(pkg.optionalDependencies || {})
]);

const EXTS = new Set(['.ts', '.tsx', '.vue', '.js', '.mjs', '.css', '.scss', '.json']);
const bare = new Map();
const electronHits = new Map();
const relHits = [];

function walk(dir) {
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) walk(p);
    else if (EXTS.has(path.extname(ent.name))) scan(p);
  }
}

function add(map, key, file) {
  if (!map.has(key)) map.set(key, { count: 0, files: new Set() });
  const rec = map.get(key);
  rec.count++;
  rec.files.add(path.relative(ROOT, file).replaceAll('\\', '/'));
}

function scan(file) {
  const text = fs.readFileSync(file, 'utf8');
  const rel = path.relative(ROOT, file).replaceAll('\\', '/');

  // import ... from 'x' / import('x') / require('x') / @import 'x'
  const re = /(?:from\s+|import\s*\(\s*|require\s*\(\s*|@import\s+)(['"])([^'"]+)\1/g;
  let m;
  while ((m = re.exec(text))) {
    const spec = m[2];
    if (spec.startsWith('.') || spec.startsWith('/') || spec.startsWith('@/') || spec.startsWith('@renderer/') || spec.startsWith('@i18n/') || spec.startsWith('@main/')) {
      if (spec.startsWith('@main/')) relHits.push({ file: rel, spec });
      continue;
    }
    if (spec.startsWith('node:') || spec === 'electron') {
      add(electronHits, spec, file);
      continue;
    }
    const name = spec.startsWith('@') ? spec.split('/').slice(0, 2).join('/') : spec.split('/')[0];
    add(bare, name, file);
  }

  if (/\bwindow\.(electron|ipcRenderer|api)\b/.test(text)) add(electronHits, 'window.*', file);
  if (/\bprocess\.(platform|versions|env|argv|cwd)\b/.test(text)) add(electronHits, 'process.*', file);
}

for (const dir of SCAN) {
  const abs = path.join(ROOT, '.upstream', dir);
  if (fs.existsSync(abs)) walk(abs);
}

const rows = [...bare.entries()]
  .map(([name, rec]) => ({ name, count: rec.count, files: rec.files.size, declared: declared.has(name) }))
  .sort((a, b) => b.count - a.count);

const missing = rows.filter((r) => !r.declared);

const out = [];
out.push('## 第三方包使用统计（渲染层 + i18n + shared）');
out.push('');
out.push('| 包 | 引用次数 | 文件数 | 上游已声明 |');
out.push('| --- | --- | --- | --- |');
for (const r of rows) out.push(`| ${r.name} | ${r.count} | ${r.files} | ${r.declared ? 'yes' : 'NO'} |`);
out.push('');
out.push('## 上游未声明的包（需补进 package.json 或改代码）');
out.push('');
out.push(missing.length ? missing.map((r) => `- ${r.name} (${r.count})`).join('\n') : '- 无');
out.push('');
out.push('## electron / node 耦合点');
out.push('');
for (const [k, v] of [...electronHits.entries()].sort((a, b) => b[1].count - a[1].count)) {
  out.push(`### ${k} — ${v.count} 处`);
  out.push([...v.files].slice(0, 40).join('\n'));
  if (v.files.size > 40) out.push(`... 其余 ${v.files.size - 40} 个文件`);
  out.push('');
}
out.push('## @main/ 引用');
out.push('');
out.push(relHits.length ? relHits.map((r) => `${r.file}: ${r.spec}`).join('\n') : '- 无');

const report = out.join('\n');
fs.writeFileSync(path.join(ROOT, 'docs/audit-imports.md'), report, 'utf8');
console.log(report);