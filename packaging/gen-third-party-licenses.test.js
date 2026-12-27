"use strict";

// Synthetic cargo-metadata test for gen-third-party-licenses.js (LG-037):
// feeds fake crate packages via stdin in a temp dir and spawns the real
// generator, covering license-only strict pass, NOTICE-only strict fail
// (no output written), NOTICE-only loose mode (notice embedded but crate
// counted missing) and symlinked LICENSE (not embedded, not counted).
// Run: node packaging/gen-third-party-licenses.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const script = path.join(__dirname, "gen-third-party-licenses.js");
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "leanget-gen-synth-"));
console.log("tmp:", tmp);

function makeCrate(name, version, license, files) {
  const dir = path.join(tmp, "crates", name);
  fs.mkdirSync(dir, { recursive: true });
  for (const [file, content] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, file), content);
  }
  return {
    id: `registry+https://synth/${name}@${version}`,
    name, version, license,
    authors: [`${name} authors`],
    manifest_path: path.join(dir, "Cargo.toml"),
  };
}

function metadataFor(packages) {
  const wsId = "path+synth-leanget";
  return {
    packages: [
      { id: wsId, name: "leanget", version: "0.0.0", license: "GPL-3.0-only", authors: [], manifest_path: path.join(tmp, "Cargo.toml") },
      ...packages,
    ],
    workspace_members: [wsId],
    resolve: {
      nodes: [
        { id: wsId, deps: packages.map((p) => ({ pkg: p.id, dep_kinds: [{ kind: null, target: null }] })) },
        ...packages.map((p) => ({ id: p.id, deps: [] })),
      ],
    },
  };
}

function runGen(label, packages, { strict = false } = {}) {
  const outPath = path.join(tmp, `${label}.txt`);
  const res = spawnSync(process.execPath, [script, outPath], {
    input: JSON.stringify(metadataFor(packages)),
    encoding: "utf8",
    cwd: tmp,
    env: { ...process.env, LEANGET_LICENSES_STRICT: strict ? "1" : "" },
  });
  const out = fs.existsSync(outPath) ? fs.readFileSync(outPath, "utf8") : null;
  console.log(`--- ${label} strict=${strict} exit=${res.status} outExists=${out !== null}`);
  console.log("stdout:", res.stdout.trim().split("\n").slice(0, 3).join(" | "));
  if (res.stderr.trim()) console.log("stderr:", res.stderr.trim().split("\n").slice(0, 4).join(" | "));
  return { res, out, outPath };
}

try {
  // Case A: license-only crate passes strict, text embedded, not in missing list.
  const alpha = makeCrate("alpha", "1.0.0", "BSD-3-Clause", {
    LICENSE: "Alpha BSD-3-Clause license text UNIQUE-ALPHA-LICENSE\n",
  });
  const a = runGen("alpha-license", [alpha], { strict: true });
  assert.strictEqual(a.res.status, 0, `license-only crate must pass strict: ${a.res.stderr}`);
  assert.ok(a.out.includes("UNIQUE-ALPHA-LICENSE"), "license text embedded");
  assert.ok(!a.out.includes("without a bundled license file"), "alpha not listed as missing");

  // Case B: NOTICE-only crate (BSD) fails strict, no output written; non-strict
  // still reproduces the NOTICE text but lists the crate as missing.
  const beta = makeCrate("beta", "2.0.0", "BSD-3-Clause", {
    NOTICE: "Beta notice text UNIQUE-BETA-NOTICE\n",
  });
  const bStrict = runGen("beta-notice-strict", [beta], { strict: true });
  assert.notStrictEqual(bStrict.res.status, 0, "NOTICE-only crate must fail strict");
  assert.strictEqual(bStrict.out, null, "strict failure must not write output file");
  assert.match(bStrict.res.stderr, /non-MIT crates without a bundled license text/);
  const bLoose = runGen("beta-notice-loose", [beta], { strict: false });
  assert.strictEqual(bLoose.res.status, 0);
  assert.ok(bLoose.out.includes("UNIQUE-BETA-NOTICE"), "NOTICE text still reproduced when present");
  assert.ok(bLoose.out.includes("beta 2.0.0"), "beta listed in missing section");
  assert.ok(bLoose.out.includes("Crates without a bundled license file"), "NOTICE does not count as coverage");

  // Case C: symlinked LICENSE is neither embedded nor counted. Creating a
  // symlink needs a privilege Developer Mode grants on Windows; where the
  // platform refuses, say so loudly instead of failing the whole gate.
  const gammaTarget = path.join(tmp, "gamma-real-license.txt");
  fs.writeFileSync(gammaTarget, "Gamma license via symlink UNIQUE-GAMMA-SYMLINK\n");
  const gamma = makeCrate("gamma", "3.0.0", "MIT", {});
  let symlinkCreated = true;
  try {
    fs.symlinkSync(gammaTarget, path.join(tmp, "crates", "gamma", "LICENSE"), "file");
  } catch (err) {
    symlinkCreated = false;
    console.log(`symlink case skipped: cannot create symlink here (${err.code || err.message})`);
  }
  if (symlinkCreated) {
    const c = runGen("gamma-symlink", [gamma], { strict: true });
    assert.strictEqual(c.res.status, 0, "MIT missing does not fail strict (only non-MIT uncovered does)");
    assert.ok(!c.out.includes("UNIQUE-GAMMA-SYMLINK"), "symlink target text must not be embedded");
    assert.ok(c.out.includes("gamma 3.0.0"), "gamma listed as missing (symlink not counted)");
    assert.match(c.res.stderr, /skipped 1 symlinked/);
  }

  console.log("gen-third-party-licenses.test.js: ok");
} finally {
  fs.rmSync(tmp, { recursive: true, force: true });
  console.log("tmp cleaned:", tmp);
}
