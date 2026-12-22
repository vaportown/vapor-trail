// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Save search-retry.jsonl beside this file. Run with Node and Vapor Trail 0.6.6.
// Each run has its own temporary database. No provider sign-in or quota is used.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const input = readFileSync(new URL("search-retry.jsonl", import.meta.url), "utf8");
const example = input.trim().split("\n").map(line => JSON.parse(line));
const start = Date.parse(example[0].timestamp) / 1000;
const root = mkdtempSync(join(tmpdir(), "trail-example-"));
const source = join(root, "example.jsonl");
function trail(...args) {
  const env = { ...process.env, TRAIL_DB: join(root, "example.db"), VAPOR_DISABLE_UPDATES: "1" };
  return JSON.parse(execFileSync("vapor", ["trail", ...args], { env, encoding: "utf8" }));
}

function report(label, minute, request) {
  const response = trail("forecast", "--account", "sample",
    "--as-of", String(start + minute * 60), "--fuel", String(request));
  const b = response.buckets[0];
  console.log({
    label, request, remaining: b.remaining_percent_at_observation,
    unattributed: b.unattributed_movement_pp, spans: b.validation.spans,
    heldOut: b.validation.held_out, range: b.fuel_range_at_observation, fit: b.fit,
  });
}

try {
  // Give each replay its own message and tool IDs within the same conversation.
  const events = [];
  for (let i = 0; i < 6; i++) {
    for (const item of example) {
      const row = structuredClone(item);
      row.timestamp = new Date(Date.parse(row.timestamp) + i * 60000).toISOString();
      row.uuid += "-" + i;
      if (row.message.id) row.message.id += "-" + i;
      if (Array.isArray(row.message.content)) {
        for (const block of row.message.content) {
          if (block.id) block.id += "-" + i;
          if (block.tool_use_id) block.tool_use_id += "-" + i;
        }
      }
      events.push(JSON.stringify(row));
    }
    writeFileSync(source, events.join("\n") + "\n");
    if (i === 0) {
      console.log(trail("sync", "--claude", source));
      console.log(trail("sync", "--claude", source));
    }
    const minute = i + 1;
    for (const n of i === 0 ? [0, 1] : [minute]) {
      trail("meter", "--account", "sample", "--provider", "anthropic", "--bucket", "weekly",
        "--used", String(35 + 3 * n), "--at", String(start + n * 60), "--reset", String(start + 200000));
    }
    if (i === 0) report("Unknown payer", minute, 60);
    trail("sync", "--claude", source, "--account", "sample", "--rebuild");
    if ([1, 3, 6].includes(minute)) report("Known payer", minute, 60);
  }
  for (const fuel of [61, 64]) report("Larger request", 6, fuel);
} finally {
  rmSync(root, { recursive: true, force: true });
}
