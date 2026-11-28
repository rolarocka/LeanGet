// Regenerates THIRD_PARTY_LICENSES.txt (embedded in leanget.exe and shown under Settings > About).
// Usage (repo root, after `cargo fetch`):
//   cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | node packaging/gen-third-party-licenses.js THIRD_PARTY_LICENSES.txt
// Generates THIRD_PARTY_LICENSES.txt from the Windows build graph (normal + build deps).
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const m = JSON.parse(fs.readFileSync(0, 'utf8'));
const byId = Object.fromEntries(m.packages.map((p) => [p.id, p]));
const nodes = Object.fromEntries(m.resolve.nodes.map((n) => [n.id, n]));
const seen = new Set();
const stack = [...m.workspace_members];
while (stack.length) {
  const id = stack.pop();
  if (seen.has(id)) continue;
  seen.add(id);
  for (const d of nodes[id].deps) {
    const kinds = d.dep_kinds.filter((k) => k.kind !== 'dev');
    if (kinds.length) stack.push(d.pkg);
  }
}
const ws = new Set(m.workspace_members);
const pkgs = [...seen].filter((id) => !ws.has(id)).map((id) => byId[id]).sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
const re = /^(licen[sc]e|copying|notice|unlicense|copyright)([-_.].*)?$/i;
const groups = new Map(); // hash -> {text, pkgs[]}
const missing = [];
for (const p of pkgs) {
  const dir = path.dirname(p.manifest_path);
  let found = 0;
  for (const f of fs.readdirSync(dir)) {
    const full = path.join(dir, f);
    if (!re.test(f) || !fs.statSync(full).isFile()) continue;
    const text = fs
      .readFileSync(full, 'utf8')
      .replace(/\r\n/g, '\n')
      .split('\n')
      .map((line) => line.trimEnd())
      .join('\n')
      .trim();
    if (!text) continue;
    found++;
    const h = crypto.createHash('sha256').update(text).digest('hex');
    if (!groups.has(h)) groups.set(h, { text, pkgs: [] });
    groups.get(h).pkgs.push(`${p.name} ${p.version}`);
  }
  if (!found) missing.push(`${p.name} ${p.version} (${p.license || 'unknown'})`);
}
let out = '';
out += 'LeanGet third-party license texts\n';
out += '================================\n\n';
out += `This file reproduces the license and notice texts shipped by the ${pkgs.length} third-party Rust crates\n`;
out += 'that are compiled into leanget.exe / leanget-host.exe (Windows target, normal and build dependencies).\n';
out += 'LeanGet itself is licensed under GPL-3.0-only (see LICENSE).\n\n';
out += 'Crates without a separate license file in their package are listed at the end with their declared SPDX license.\n\n';
const sorted = [...groups.values()].sort((a, b) => a.pkgs[0].localeCompare(b.pkgs[0]));
for (const g of sorted) {
  out += '-'.repeat(78) + '\n';
  out += g.pkgs.join(', ') + '\n';
  out += '-'.repeat(78) + '\n\n' + g.text + '\n\n';
}
if (missing.length) {
  out += '-'.repeat(78) + '\nCrates without a bundled license file (declared SPDX expression only)\n' + '-'.repeat(78) + '\n\n';
  out += missing.join('\n') + '\n';
}
fs.writeFileSync(process.argv[2], out);
console.log(`${pkgs.length} crates, ${groups.size} distinct texts, ${missing.length} without file, ${(out.length / 1024).toFixed(0)} KiB`);
if (missing.length) console.log(missing.join('\n'));
