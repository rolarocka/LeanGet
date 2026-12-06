// Regenerates THIRD_PARTY_LICENSES.txt (embedded in leanget.exe and shown under Settings > About).
// Usage (repo root, after `cargo fetch`):
//   cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | node packaging/gen-third-party-licenses.js THIRD_PARTY_LICENSES.txt
// Generates THIRD_PARTY_LICENSES.txt from the Windows build graph (normal + build deps).
// Crates without a bundled license file are listed with their declared SPDX license and authors.
// LG-037: a crate whose SPDX does not offer MIT never gets the MIT text printed as if it were
// its license — those are warned about loudly on stderr, and with LEANGET_LICENSES_STRICT=1
// the generator exits 1 so a release cannot silently ship a mislabeled license file.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const MIT_TEXT = `MIT License

Copyright (c) the authors listed for the crate above

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;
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
const missingMit = [];
const missingOther = [];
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
  if (!found) {
    // WHY: MIT/BSD-style licenses require the copyright notice even when a crate ships no license
    // file, so keep the declared authors as the copyright holders next to the SPDX expression.
    const authors = (p.authors || []).map((a) => a.replace(/\s*<[^>]*>/g, '').trim()).filter(Boolean);
    const entry = `${p.name} ${p.version} (${p.license || 'unknown'})${authors.length ? ` - Copyright (c) ${authors.join(', ')}` : ''}`;
    missing.push(entry);
    // MIT-0 is a different license (no attribution); only the plain MIT token counts.
    if (/(^|[^A-Za-z0-9-])MIT([^A-Za-z0-9-]|$)/.test(p.license || '')) {
      missingMit.push(entry);
    } else {
      missingOther.push(entry);
    }
  }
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
  out += '-'.repeat(78) + '\nCrates without a bundled license file (declared license and package authors)\n' + '-'.repeat(78) + '\n\n';
  out += missing.join('\n') + '\n\n';
  out += 'These crates are used under the license terms named above; the copyright holders are the\n';
  out += 'authors declared in their package manifests.\n';
  if (missingMit.length) {
    const hasApacheText = [...groups.values()].some((g) => g.text.includes('Apache License'));
    out += 'For crates used under the MIT license, the license text is:\n\n';
    out += MIT_TEXT + '\n';
    if (hasApacheText) {
      out += '\nThe full Apache-2.0 text appears above for the dual-licensed crates.\n';
    }
  }
  if (missingOther.length) {
    out += '\nThe following crates declare a license that is NOT MIT and ship no license file, so no\n';
    out += 'license text is reproduced for them above; obtain their full text from the upstream\n';
    out += 'repository before distributing:\n\n';
    out += missingOther.join('\n') + '\n';
  }
}
fs.writeFileSync(process.argv[2], out);
console.log(`${pkgs.length} crates, ${groups.size} distinct texts, ${missing.length} without file, ${(out.length / 1024).toFixed(0)} KiB`);
if (missing.length) console.log(missing.join('\n'));
if (missing.length) {
  console.error(
    `WARNING(gen-third-party-licenses): ${missing.length} crate(s) ship no license file ` +
    `(${missingMit.length} MIT, ${missingOther.length} non-MIT) — see the end of the generated file.`
  );
}
if (missingOther.length) {
  console.error(
    'ERROR(gen-third-party-licenses): non-MIT crates without a bundled license text:\n' +
    missingOther.map((e) => `  - ${e}`).join('\n')
  );
  if (process.env.LEANGET_LICENSES_STRICT === '1') {
    console.error('LEANGET_LICENSES_STRICT=1: failing the generator instead of shipping a potentially mislabeled license file.');
    process.exit(1);
  }
}
