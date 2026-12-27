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
// Code-point comparator: localeCompare is ICU/locale-dependent across Node builds, so it
// can order the same names differently on Linux vs the Windows CI runner.
const cpCompare = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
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
const pkgs = [...seen].filter((id) => !ws.has(id)).map((id) => byId[id]).sort((a, b) => cpCompare(a.name, b.name) || cpCompare(a.version, b.version));
// Files matching `re` are reproduced into the output when present, but only a
// real license stem counts as license coverage (`found`): a NOTICE or COPYRIGHT
// file alone never proves the license text shipped with the crate.
const re = /^(licen[sc]e|copying|notice|unlicense|copyright)([-_.].*)?$/i;
const licenseRe = /^(licen[sc]e|copying|unlicense)([-_.].*)?$/i;
const MAX_EMBEDDED_BYTES = 1024 * 1024; // 1 MiB: cap embedded file size.
let skippedSymlinks = 0;
let skippedOversized = 0;
const groups = new Map(); // hash -> {text, pkgs[], h} (h = sha256 hex, unique per group)
const missing = [];
const missingMit = [];
const missingOther = [];
const missingOtherLicenses = []; // parallel to missingOther: declared SPDX per entry
for (const p of pkgs) {
  const dir = path.dirname(p.manifest_path);
  let found = 0;
  // Sort entries: readdirSync order is filesystem-dependent (NTFS vs ext4).
  for (const f of fs.readdirSync(dir).sort(cpCompare)) {
    if (!re.test(f)) continue;
    const full = path.join(dir, f);
    // lstat (not stat): a symlinked license file does not count and is not
    // embedded — following it could pull in a file outside the crate package.
    // Oversized files are skipped for the same containment reason; both are
    // reported as a warning count at the end (they never count as coverage).
    const st = fs.lstatSync(full);
    if (st.isSymbolicLink()) { skippedSymlinks++; continue; }
    if (!st.isFile()) continue;
    if (st.size > MAX_EMBEDDED_BYTES) { skippedOversized++; continue; }
    const text = fs
      .readFileSync(full, 'utf8')
      .replace(/\r\n/g, '\n')
      .split('\n')
      .map((line) => line.trimEnd())
      .join('\n')
      .trim();
    if (!text) continue;
    // NOTICE/COPYRIGHT texts stay reproduced above, but never count toward found.
    if (licenseRe.test(f)) found++;
    const h = crypto.createHash('sha256').update(text).digest('hex');
    if (!groups.has(h)) groups.set(h, { text, pkgs: [], h });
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
      missingOtherLicenses.push(p.license || '');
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
// Total order: pkgs element-wise by code point, then shorter pkgs array first, then the
// group's sha256 hex `h` (unique per group, so ties never fall back to insertion order).
const sorted = [...groups.values()].sort((a, b) => {
  const n = Math.min(a.pkgs.length, b.pkgs.length);
  for (let i = 0; i < n; i++) {
    const c = cpCompare(a.pkgs[i], b.pkgs[i]);
    if (c) return c;
  }
  if (a.pkgs.length !== b.pkgs.length) return a.pkgs.length - b.pkgs.length;
  return cpCompare(a.h, b.h);
});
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
    out += '\nThe following crates declare a license that is NOT MIT and ship no license file:\n\n';
    out += missingOther.join('\n') + '\n';
    // LG-011: an Apache-2.0-only crate without a bundled text (e.g. stacksafe) is covered
    // by the canonical Apache text already reproduced above for dual-licensed crates —
    // reuse that exact text instead of shipping the entry uncovered. Anything that is
    // not Apache-2.0 stays explicitly uncovered and fails strict mode below.
    const apacheGroup = [...groups.values()].find(
      (g) => g.text.includes('Apache License') && g.text.includes('Version 2.0')
    );
    const apacheCovered = missingOther.filter((_, i) =>
      /(^|[^A-Za-z0-9-])Apache-2\.0/.test(missingOtherLicenses[i] || '')
    );
    if (apacheGroup && apacheCovered.length === missingOther.length) {
      out += '\nFor crates used under the Apache-2.0 license, the license text is:\n\n';
      out += apacheGroup.text + '\n';
    } else if (apacheGroup && apacheCovered.length) {
      out += '\nFor the Apache-2.0 crates among them, the license text is:\n\n';
      out += apacheGroup.text + '\n';
      out += '\nThe remaining crates above declare no Apache-2.0 license and ship no license\n';
      out += 'file; obtain their full text from the upstream repository before distributing.\n';
    } else {
      out += '\nNo license text is reproduced for these crates above; obtain their full text from\n';
      out += 'the upstream repository before distributing.\n';
    }
  }
}
// Normalize line endings before writing: CRLF from a Windows checkout
// (core.autocrlf) of this script — e.g. inside the MIT_TEXT template literal —
// must not leak into the output and break the hash comparison against the
// committed LF THIRD_PARTY_LICENSES.txt.
out = out.replace(/\r\n/g, '\n');
// Strict verdict BEFORE writing the output (LG-037): in strict mode a failure
// must not leave a fresh-looking output file behind that downstream steps
// could mistake for a passed freshness check. missingOther was computed
// during the crate loop above; uncoveredOther derives from it here.
const apacheGroupForStrict = [...groups.values()].find(
  (g) => g.text.includes('Apache License') && g.text.includes('Version 2.0')
);
const uncoveredOther = missingOther.filter(
  (_, i) =>
    !(
      apacheGroupForStrict &&
      /(^|[^A-Za-z0-9-])Apache-2\.0/.test(missingOtherLicenses[i] || '')
    )
);
if (uncoveredOther.length) {
  console.error(
    'ERROR(gen-third-party-licenses): non-MIT crates without a bundled license text:\n' +
    uncoveredOther.map((e) => `  - ${e}`).join('\n')
  );
  if (process.env.LEANGET_LICENSES_STRICT === '1') {
    console.error('LEANGET_LICENSES_STRICT=1: failing the generator instead of shipping a potentially mislabeled license file.');
    process.exit(1);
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
if (skippedSymlinks || skippedOversized) {
  console.error(
    `WARNING(gen-third-party-licenses): skipped ${skippedSymlinks} symlinked and ` +
    `${skippedOversized} oversized (>${MAX_EMBEDDED_BYTES} bytes) license/notice file(s); ` +
    'they are not embedded and do not count as license coverage.'
  );
}
