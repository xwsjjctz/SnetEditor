#!/usr/bin/env node
// Dump one UWin APU POU as readable FBD wiring, with record-point references
// resolved to base.db tag names. Read-only: runs `snet ... inspect` twice.
//
//   node fbd-dump.mjs <PROJECT> <POU> [--system-dir DIR] [--links] [--json]
//
// <PROJECT> = UWin project root (the folder holding Data01/ and Cfg/)
// <POU>     = exact POU name (MotorA, PRG001, ...) or a substring match

import { execFileSync } from "node:child_process";
import { existsSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// <repo>/.agents/skills/snet/scripts/fbd-dump.mjs -> <repo>. realpath resolves the
// ~/.agents (or ~/.claude) skills junction, so no repo folder name is hard-coded here.
const REPO_ROOT = join(dirname(realpathSync(fileURLToPath(import.meta.url))), "..", "..", "..", "..");
const DEFAULT_SYSTEM_DIR = join(REPO_ROOT, "ref", "UWinTechPro1.07a", "System");

const argv = process.argv.slice(2);
const flags = new Set(argv.filter((a) => a.startsWith("--")));
const positional = argv.filter((a) => !a.startsWith("--"));
const systemDirIndex = argv.indexOf("--system-dir");
const systemDir =
  systemDirIndex >= 0 ? argv[systemDirIndex + 1] : DEFAULT_SYSTEM_DIR;

if (positional.length < 2) {
  console.error(
    "usage: node fbd-dump.mjs <PROJECT> <POU> [--system-dir DIR] [--links] [--json]",
  );
  process.exit(2);
}
const [project, pouQuery] = positional;

function snetBinary() {
  const candidates = [
    process.env.SNET_BIN,
    "snet",
    join(homedir(), ".cargo", "bin", "snet.exe"),
    join(REPO_ROOT, "target", "release", "snet.exe"),
    join(REPO_ROOT, "target", "debug", "snet.exe"),
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (candidate === "snet") return candidate; // let the shell resolve it
    if (existsSync(candidate)) return candidate;
  }
  throw new Error("snet.exe not found; set SNET_BIN to its path");
}

function runSnet(args) {
  const bin = snetBinary();
  const out = execFileSync(bin, args, {
    maxBuffer: 256 * 1024 * 1024,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  return JSON.parse(out);
}

const systemArgs = existsSync(systemDir) ? ["--system-dir", systemDir] : [];
const apu = runSnet([
  "--output",
  "json",
  "apu",
  "inspect",
  project,
  ...systemArgs,
  "--blocks",
]);
const catalog = runSnet(["--output", "json", "project", "inspect", project]);

// ---- resolve pins -----------------------------------------------------------------

const tagByIndex = new Map(
  (catalog.points || []).map((point) => [point.packed_index, point]),
);

// Local variables: the pin's kind_code names the variable area, the reference indexes into it —
// 4 = VAR_INPUT (1-based), 5 = VAR_OUTPUT (0-based), 6 = VAR_TEMP (0-based). Checked against
// MotorA/ValveD/TPr in CS01 (DVDRV's QOC/QOP/QCL/DS write DVDO/SRDO/SPDO/DS).
function localNames(pou) {
  const area = { VAR_INPUT: [], VAR_OUTPUT: [], VAR_TEMP: [] };
  for (const section of pou.variables) {
    if (section.kind in area) area[section.kind] = section.variables.map((v) => v.name);
  }
  return area;
}

function localName(pin, locals) {
  switch (pin.kind_code) {
    case 4: return locals.VAR_INPUT[pin.reference - 1];
    case 5: return locals.VAR_OUTPUT[pin.reference];
    case 6: return locals.VAR_TEMP[pin.reference];
    default: return undefined;
  }
}

function describePin(pin, locals) {
  if (!pin || pin.kind === "unconnected") return null;
  if (pin.kind === "constant") {
    return { text: fmt(pin.value), kind: "const" };
  }
  if (pin.kind === "local_variable") {
    const name = localName(pin, locals);
    return {
      text: name ? `${name}（FB 内部变量）` : `local#${pin.reference}`,
      kind: "local",
      tag: name,
    };
  }
  if (pin.kind === "record_point") {
    const hit = tagByIndex.get(pin.reference);
    const infoId =
      pin.info_id !== undefined ? ` info_id=0x${pin.info_id.toString(16)}` : "";
    if (hit) {
      const io =
        hit.module_address === null || hit.module_address === undefined
          ? ""
          : ` [模件${hit.module_address}/CH${hit.channel}]`;
      const comment = hit.comment ? `  # ${hit.comment}` : "";
      return { text: `${hit.tag}${io}${comment}`, kind: "point", tag: hit.tag };
    }
    if (pin.reference >= 0x01000000) {
      return { text: `InfoID 0x${pin.reference.toString(16)}（不在 base.db）`, kind: "info" };
    }
    return { text: `记录点#${pin.reference}${infoId}（不在点表）`, kind: "point" };
  }
  return { text: `${pin.kind}#${pin.reference}`, kind: pin.kind };
}

function fmt(value) {
  if (value === undefined || value === null) return "0";
  return Number.isInteger(value) ? String(value) : String(value);
}

// ---- JSON pass-through ------------------------------------------------------------

const dataset = (apu.datasets || []).find(
  (d) => d.document && (d.document.pous || []).length,
);
const document = dataset?.document;
if (!document) {
  console.error("no parsed DataNN/apu dataset in this project");
  process.exit(1);
}

const matches = document.pous.filter((pou) =>
  pou.name.toLowerCase().includes(pouQuery.toLowerCase()),
);
if (matches.length === 0) {
  console.error(
    `no POU matches "${pouQuery}". Available: ${document.pous
      .map((p) => p.name)
      .join(", ")}`,
  );
  process.exit(1);
}

if (flags.has("--json")) {
  const resolved = matches.map((pou) => {
    const locals = localNames(pou);
    return {
      name: pou.name,
      kind: pou.kind,
      description: pou.description,
      blocks: pou.blocks.map((block) => ({
        index: `0x${block.index.toString(16)}`,
        type: block.type_name,
        network: block.network,
        at: [block.x, block.y],
        inputs: block.inputs
          .map((pin, i) => {
            const described = describePin(pin, locals);
            return described
              ? { pin: i + 1, negated: pin.negated, ...described }
              : null;
          })
          .filter(Boolean),
        outputs: block.outputs
          .map((pin, i) => {
            const described = describePin(pin, locals);
            return described ? { pin: i + 1, ...described } : null;
          })
          .filter(Boolean),
        from: pou.links
          .filter((link) => link.target_block === block.index)
          .map((link) => ({
            source: `0x${link.source_block.toString(16)}`,
            target_pin: link.target_pin + 1,
          })),
      })),
      links: pou.links.map((link) => ({
        from: `0x${link.source_block.toString(16)}`,
        to: `0x${link.target_block.toString(16)}`,
        to_pin: link.target_pin + 1,
      })),
      labels: pou.labels.map((label) => label.text).filter(Boolean),
      variables: pou.variables.flatMap((section) =>
        section.variables.map((variable) => ({
          section: section.kind,
          name: variable.name,
          type: variable.data_type,
          initial: variable.initial,
          retain: variable.retain,
          comment: variable.comment,
        })),
      ),
    };
  });
  console.log(JSON.stringify(resolved, null, 1));
  process.exit(0);
}

// ---- text render -----------------------------------------------------------------

for (const pou of matches) {
  const locals = localNames(pou);
  console.log(
    `\n=== ${pou.name} (${pou.kind}, ${pou.blocks.length} blocks, ${pou.links.length} links) ===`,
  );
  if (pou.description) {
    console.log(pou.description.trim().replace(/\r?\n/g, " / ").slice(0, 300));
  }

  const labels = pou.labels
    .map((label) => String(label.text || "").trim().replace(/\r?\n/g, "／"))
    .filter(Boolean);
  if (labels.length) console.log(`画布文字: ${labels.join(" | ")}`);

  const inputsInto = new Map();
  for (const link of pou.links) {
    const key = `${link.target_block}:${link.target_pin + 1}`;
    inputsInto.set(key, `0x${link.source_block.toString(16)}.Q`);
  }

  for (const block of [...pou.blocks].sort((a, b) => a.index - b.index)) {
    console.log(
      `\n0x${block.index.toString(16)}  ${block.type_name}${
        block.type_name_zh ? ` (${block.type_name_zh})` : ""
      }   net=${block.network}  @${block.x},${block.y}`,
    );
    block.inputs.forEach((pin, i) => {
      const described = describePin(pin, locals);
      const wired = inputsInto.get(`${block.index}:${i + 1}`);
      if (!described && !wired) return;
      const value = described ? described.text : "（连线）";
      const link = wired ? `   ← ${wired}` : "";
      const negated = pin.negated ? "  [取反]" : "";
      console.log(`    in  p${i + 1}  ${value}${negated}${link}`);
    });
    block.outputs.forEach((pin, i) => {
      const described = describePin(pin, locals);
      if (!described) return;
      console.log(`    out q${i + 1}  ${described.text}`);
    });
  }

  if (flags.has("--links")) {
    console.log("\n连线:");
    for (const link of pou.links) {
      console.log(
        `  0x${link.source_block.toString(16)}.Q → 0x${link.target_block.toString(
          16,
        )}.p${link.target_pin + 1}   (id ${link.id}, kind ${link.kind_code})`,
      );
    }
  }
}
