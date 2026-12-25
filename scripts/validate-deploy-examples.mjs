#!/usr/bin/env node
// Static validation for the generic deployment examples (no VPS/production assumptions).
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const root = process.cwd();
const quadletDir = join(root, "deploy/examples/quadlet");
const failures = [];
const fail = (message) => failures.push(message);
const read = (path) => readFileSync(join(root, path), "utf8");
const activeLines = (text) =>
  text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith("#") && !line.startsWith(";"));
const parseSections = (text) => {
  const sections = new Map();
  let current = "";
  for (const line of activeLines(text)) {
    const header = /^\[([^\]]+)\]$/.exec(line);
    if (header) {
      current = header[1];
      if (!sections.has(current)) sections.set(current, []);
      continue;
    }
    if (!sections.has(current)) sections.set(current, []);
    sections.get(current).push(line);
  }
  return sections;
};
const positiveIntegerOption = (sections, section, key) => {
  const prefix = key + "=";
  const entries = (sections.get(section) ?? []).filter((line) => line.startsWith(prefix));
  if (entries.length !== 1) {
    fail(`[${section}] ${key} must appear exactly once`);
    return null;
  }
  const raw = entries[0].slice(prefix.length);
  if (!/^[0-9]+$/.test(raw) || !Number.isSafeInteger(Number(raw)) || Number(raw) <= 0) {
    fail(`[${section}] ${key} must be a positive integer (got ${raw})`);
    return null;
  }
  return Number(raw);
};

const required = [
  "deploy/examples/quadlet/narou-rs.container",
  "deploy/examples/quadlet/narou-rs-data.volume",
  "deploy/examples/quadlet/narou-rs-config.volume",
  "deploy/examples/quadlet/narou-rs-cache.volume",
  "deploy/examples/quadlet/narou-rs-tmp.volume",
  "deploy/examples/quadlet/narou-rs.env.example",
  "deploy/examples/quadlet/README.md",
  "deploy/examples/cloudflared/config.example.yml",
];
for (const path of required) {
  if (!existsSync(join(root, path))) fail("missing required example: " + path);
}
for (const old of ["deploy/quadlet", "deploy/cloudflared", ".env.example"]) {
  if (existsSync(join(root, old))) fail("legacy path must not remain: " + old);
}

if (existsSync(quadletDir)) {
  const entries = readdirSync(quadletDir).sort();
  for (const name of entries) {
    if (!/\.(container|volume|example|md)$/.test(name)) {
      fail("unexpected file in deploy/examples/quadlet: " + name);
    }
  }
}

if (existsSync(join(root, "deploy/examples/quadlet/narou-rs.container"))) {
  const unit = read("deploy/examples/quadlet/narou-rs.container");
  const active = activeLines(unit);
  const has = (line) => active.includes(line);
  for (const line of [
    "Image=ghcr.io/rumia-channel/narou-rs:stable",
    "PublishPort=127.0.0.1:8080:8080",
    "Volume=narou-rs-data.volume:/data",
    "Volume=narou-rs-config.volume:/config",
    "Volume=narou-rs-cache.volume:/cache",
    "Volume=narou-rs-tmp.volume:/tmp",
    "EnvironmentFile=%h/.config/narou-rs/narou-rs.env",
    "ReadOnly=true",
    "ReadOnlyTmpfs=false",
    "StopTimeout=60",
    "Restart=on-failure",
    "RestartSec=5",
    "TimeoutStopSec=90",
  ]) {
    if (!has(line)) fail("narou-rs.container is missing active line: " + line);
  }
  for (const forbidden of [
    /^MemoryHigh=/,
    /^MemoryMax=/,
    /^CPUQuota=/,
    /^PidsLimit=/,
    /^Tmpfs=/,
    /^AutoUpdate=/,
  ]) {
    if (active.some((line) => forbidden.test(line))) {
      fail("narou-rs.container must not enable by default: " + forbidden);
    }
  }
  if (!/^#\s*AutoUpdate=registry\s*$/m.test(unit)) {
    fail("narou-rs.container must document optional # AutoUpdate=registry");
  }
  if (!/^\[Service\][\s\S]*?^Restart=on-failure$/m.test(unit)) {
    fail("Restart=on-failure must be in [Service]");
  }
  if (!/^\[Service\][\s\S]*?^TimeoutStopSec=90$/m.test(unit)) {
    fail("TimeoutStopSec=90 must be in [Service]");
  }
  const sections = parseSections(unit);
  const stopTimeout = positiveIntegerOption(sections, "Container", "StopTimeout");
  const timeoutStopSec = positiveIntegerOption(sections, "Service", "TimeoutStopSec");
  if (stopTimeout !== null && timeoutStopSec !== null && stopTimeout >= timeoutStopSec) {
    fail(
      `[Container] StopTimeout (${stopTimeout}) must be shorter than [Service] TimeoutStopSec (${timeoutStopSec}) so systemd does not terminate Podman's stop handling early`
    );
  }
}

for (const name of ["data", "config", "cache", "tmp"]) {
  const path = "deploy/examples/quadlet/narou-rs-" + name + ".volume";
  if (existsSync(join(root, path))) {
    const text = read(path);
    if (!/^\[Volume\]$/m.test(text)) fail(path + " must define [Volume]");
    if (!/^Driver=local$/m.test(text)) fail(path + " must use the local driver");
  }
}

if (existsSync(join(root, "deploy/examples/quadlet/narou-rs.env.example"))) {
  const env = read("deploy/examples/quadlet/narou-rs.env.example");
  const activeEnv = activeLines(env);
  for (const line of [
    "NAROU_RS_PROFILE=server",
    "NAROU_RS_LIBRARY=/data/library",
    "NAROU_RS_CONFIG_DIR=/config",
    "NAROU_RS_CACHE_DIR=/cache",
    "NAROU_RS_TMP_DIR=/tmp",
    "NAROU_RS_BIND=0.0.0.0",
    "NAROU_RS_PORT=8080",
    "NAROU_RS_CONTENT_BACKEND=s3",
    "NAROU_RS_ASSET_BACKEND=s3",
    "S3_ENDPOINT=https://s3.example.com",
  ]) {
    if (!activeEnv.includes(line)) fail("narou-rs.env.example is missing active line: " + line);
  }
  for (const needle of [
    "# NAROU_RS_CONTENT_BACKEND=sqlite",
    "# NAROU_RS_ASSET_BACKEND=local",
    "NAROU_WEB_PASSWORD_FILE",
    "S3_ACCESS_KEY_ID_FILE",
    "S3_SECRET_ACCESS_KEY_FILE",
    "NAROU_ALLOW_NO_PASSWORD=1",
    "external-api.allowed-origins",
  ]) {
    if (!env.includes(needle)) fail("narou-rs.env.example is missing documented example: " + needle);
  }
  if (activeEnv.some((line) => line.startsWith("NAROU_ALLOW_NO_PASSWORD="))) {
    fail("NAROU_ALLOW_NO_PASSWORD must not be enabled in the sample");
  }
  if (activeEnv.some((line) => /^S3_(ACCESS_KEY_ID|SECRET_ACCESS_KEY)=/.test(line))) {
    fail("real-looking S3 credentials must not be active in the sample");
  }
  if (activeEnv.some((line) => /^NAROU_WEB_PASSWORD=/.test(line))) {
    fail("Basic auth password must not be active in the sample");
  }
  if (/wasabisys\.com|ap-northeast-1|KAGOYA/i.test(env)) {
    fail("env example must not depend on a specific provider/region/VPS");
  }
}

if (existsSync(join(root, "deploy/examples/cloudflared/config.example.yml"))) {
  const cf = read("deploy/examples/cloudflared/config.example.yml");
  if (!cf.includes("127.0.0.1:8080")) {
    fail("cloudflared example must show the loopback host service");
  }
  if (!cf.includes("http://narou-rs:8080")) {
    fail("cloudflared example must document same-network container name usage");
  }
}

if (failures.length > 0) {
  console.error("Deployment example validation failed:");
  for (const message of failures) console.error(" - " + message);
  process.exit(1);
}
console.log("Deployment example validation passed (" + required.length + " files checked).");
