#!/usr/bin/env node
// Regenerate the PNG copies of the Windows tray icon set from the tracked .ico files.
//
// The Windows build (rc.exe, Inno Setup, and the TSF language-profile icon) only accepts
// .ico, so the ICO files stay the single build source. Every ICO frame in this repo is a
// full PNG stream, so the largest frame can be extracted byte-for-byte into a .png copy.
// Those copies exist purely so tools that cannot read .ico still get the artwork.
//
// Usage: node ime/windows/resources/sync-icon-pngs.mjs [--check]
//   --check  verify the committed PNGs match what the ICOs contain; exit 1 on drift.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const resourcesDir = dirname(fileURLToPath(import.meta.url));

// Which ICO feeds which PNG copy, and the size to extract. 256 is the largest frame and
// the one an agent-friendly preview should carry.
const ICONS = [
  { ico: "dsh-speech-ime.ico", png: "dsh-speech-ime.png", size: 256 },
  { ico: "dsh-speech-ime-recording.ico", png: "dsh-speech-ime-recording.png", size: 256 },
  { ico: "dsh-speech-ime-busy.ico", png: "dsh-speech-ime-busy.png", size: 256 },
  { ico: "dsh-speech-ime-preview.ico", png: "dsh-speech-ime-preview.png", size: 256 },
];

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function isPng(buffer) {
  return buffer.length >= PNG_SIGNATURE.length && buffer.subarray(0, 8).equals(PNG_SIGNATURE);
}

// Walk the ICONDIR/ICONDIRENTRY table and return {size, data} for every frame.
function readIcoFrames(buffer, name) {
  if (buffer.length < 6) throw new Error(`${name}: file is too small to be an ICO`);
  if (buffer.readUInt16LE(0) !== 0 || buffer.readUInt16LE(2) !== 1) {
    throw new Error(`${name}: not an ICO (bad reserved/type header)`);
  }
  const count = buffer.readUInt16LE(4);
  const frames = [];
  for (let i = 0; i < count; i += 1) {
    const entry = 6 + i * 16;
    if (entry + 16 > buffer.length) throw new Error(`${name}: truncated icon directory`);
    const width = buffer[entry] === 0 ? 256 : buffer[entry];
    const bytes = buffer.readUInt32LE(entry + 8);
    const offset = buffer.readUInt32LE(entry + 12);
    if (offset + bytes > buffer.length) throw new Error(`${name}: frame ${i} runs past end of file`);
    frames.push({ size: width, data: buffer.subarray(offset, offset + bytes) });
  }
  return frames;
}

// Pull the requested size out of one ICO and assert it really is a standalone PNG stream.
function extractPng(icoName, size) {
  const icoPath = join(resourcesDir, icoName);
  const frames = readIcoFrames(readFileSync(icoPath), icoName);
  const frame = frames.find((candidate) => candidate.size === size);
  if (!frame) {
    const available = frames.map((candidate) => candidate.size).join(", ");
    throw new Error(`${icoName}: no ${size}px frame (have ${available})`);
  }
  if (!isPng(frame.data)) {
    throw new Error(`${icoName}: ${size}px frame is a BMP/DIB payload, not PNG; cannot copy losslessly`);
  }
  return frame.data;
}

// Accept both invocation styles so this stays usable from a plain shell and from CI.
const checkOnly = process.argv.includes("--check");

let failures = 0;
for (const { ico, png, size } of ICONS) {
  const desired = extractPng(ico, size);
  const pngPath = join(resourcesDir, png);

  let current = null;
  try {
    current = readFileSync(pngPath);
  } catch {
    current = null;
  }

  if (current !== null && current.equals(desired)) {
    console.log(`ok      ${png} (${size}x${size}, matches ${ico})`);
    continue;
  }

  if (checkOnly) {
    console.error(`drift   ${png} does not match the ${size}px frame of ${ico}; run without --check to regenerate`);
    failures += 1;
    continue;
  }

  writeFileSync(pngPath, desired);
  console.log(`wrote   ${png} (${size}x${size} from ${ico})`);
}

if (failures > 0) process.exitCode = 1;