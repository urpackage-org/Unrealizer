#!/usr/bin/env node
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
// Validate glTF files with the Khronos validator (npm package `gltf-validator`).
//   node scripts/gltf-validate.js file.gltf ...            prints one line per file
//   node scripts/gltf-validate.js --list files.txt --json out.json
// Exit code 1 when any file has errors. Used by scripts/test-all.
"use strict";
const fs = require("fs");
const path = require("path");
const validator = require("gltf-validator");

async function main() {
  const args = process.argv.slice(2);
  let files = [];
  let jsonOut = null;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--list") files.push(...fs.readFileSync(args[++i], "utf8").split("\n").filter(Boolean));
    else if (args[i] === "--json") jsonOut = args[++i];
    else files.push(args[i]);
  }
  const results = [];
  for (const file of files) {
    const entry = { file, errors: 0, warnings: 0, messages: [] };
    try {
      const report = await validator.validateBytes(new Uint8Array(fs.readFileSync(file)), {
        uri: path.basename(file),
        maxIssues: 50,
        externalResourceFunction: (uri) =>
          new Promise((resolve, reject) => {
            try {
              resolve(new Uint8Array(fs.readFileSync(path.resolve(path.dirname(file), decodeURIComponent(uri)))));
            } catch (e) {
              reject(e.toString());
            }
          }),
      });
      entry.errors = report.issues.numErrors;
      entry.warnings = report.issues.numWarnings;
      entry.messages = report.issues.messages
        .filter((m) => m.severity === 0)
        .slice(0, 5)
        .map((m) => `${m.code} ${m.pointer || ""}: ${m.message}`);
    } catch (e) {
      entry.errors = 1;
      entry.messages = [String(e)];
    }
    results.push(entry);
    console.log(`${entry.errors ? "FAIL" : "ok  "} ${file}  errors=${entry.errors} warnings=${entry.warnings}`);
    for (const m of entry.messages) console.log(`     ${m}`);
  }
  if (jsonOut) fs.writeFileSync(jsonOut, JSON.stringify(results, null, 1));
  process.exit(results.some((r) => r.errors) ? 1 : 0);
}
main();
