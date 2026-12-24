// Fetch the bundled Clash core (mihomo, unmodified upstream binary) as a
// Tauri sidecar, Clash Verge style. Pinned version + SHA-256 verified.
// mihomo is GPL-3.0; see THIRD_PARTY_NOTICES.md. The binary is renamed to
// clash-core (upstream asks downstream projects not to use its name).
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync, copyFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { join, resolve } from "node:path";

const CORE_VERSION = "1.19.35";
const TARGET_ASSETS = {
  "aarch64-apple-darwin": {
    archive: `mihomo-darwin-arm64-v${CORE_VERSION}.gz`,
    sha256: "82964a173f0c8741e22cf361dd9b78da1e8840c02ec0a1af6b5aa849a684aed7",
    outName: "clash-core-aarch64-apple-darwin",
    isZip: false,
  },
  "x86_64-apple-darwin": {
    archive: `mihomo-darwin-amd64-v1-v${CORE_VERSION}.gz`,
    sha256: "567882f7d0d037947046a572c5c89e647f9e1fb4d66274f6ecb3d31e880acc4d",
    outName: "clash-core-x86_64-apple-darwin",
    isZip: false,
  },
  "x86_64-pc-windows-msvc": {
    archive: `mihomo-windows-amd64-v1-v${CORE_VERSION}.zip`,
    sha256: "41c6bb95874d4975a4438e7afbebbb148cfc3167bf81d421a7243ceb9a338962",
    outName: "clash-core-x86_64-pc-windows-msvc.exe",
    isZip: true,
  },
  // Android: shipped as libclashcore.so in jniLibs so it is extracted to
  // nativeLibraryDir (exec-permitted); spawned as a separate process.
  "aarch64-linux-android": {
    archive: `mihomo-android-arm64-v8-v${CORE_VERSION}.gz`,
    sha256: "e4392f29e9f9858772570c5bac5e5e21d64e8cd7794759c2fdffad17a3201824",
    outName: "libclashcore.so",
    isZip: false,
    android: true,
  },
};

function defaultHostTargets() {
  if (process.platform === "darwin") {
    return process.arch === "arm64" ? ["aarch64-apple-darwin"] : ["x86_64-apple-darwin"];
  }
  if (process.platform === "win32") return ["x86_64-pc-windows-msvc"];
  return [];
}

function parseTargetsArg(argv) {
  const idx = argv.indexOf("--targets");
  if (idx >= 0 && argv[idx + 1]) {
    return argv[idx + 1].split(",").map((s) => s.trim()).filter(Boolean);
  }
  return defaultHostTargets();
}

async function fetchBinaryForTarget(target, binDir) {
  const spec = TARGET_ASSETS[target];
  if (!spec) throw new Error(`Unsupported clash-core target triple: ${target}`);
  const destDir = spec.android
    ? resolve(process.cwd(), "src-tauri", "gen", "android", "app", "src", "main", "jniLibs", "arm64-v8a")
    : binDir;
  mkdirSync(destDir, { recursive: true });
  const destPath = join(destDir, spec.outName);
  const stampPath = join(destDir, `.clash-core-version-${target}`);
  const stamped = existsSync(stampPath) ? readFileSync(stampPath, "utf8").trim() : "";
  if (existsSync(destPath) && statSync(destPath).size > 1024 * 1024 && stamped === CORE_VERSION) {
    console.log(`[clash-core] already present (v${CORE_VERSION}): ${destPath}`);
    return;
  }
  const url = `https://github.com/MetaCubeX/mihomo/releases/download/v${CORE_VERSION}/${spec.archive}`;
  console.log(`[clash-core] downloading ${url}`);
  const resp = await fetch(url, { redirect: "follow" });
  if (!resp.ok) throw new Error(`Failed to download ${url}: HTTP ${resp.status}`);
  const bytes = Buffer.from(await resp.arrayBuffer());
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (digest !== spec.sha256) {
    throw new Error(`SHA-256 mismatch for ${spec.archive}: got ${digest}, expected ${spec.sha256}`);
  }
  const tmpDir = join(destDir, `.tmp-clash-${target}`);
  rmSync(tmpDir, { recursive: true, force: true });
  mkdirSync(tmpDir, { recursive: true });
  const archivePath = join(tmpDir, spec.archive);
  writeFileSync(archivePath, bytes);
  try {
    let extracted;
    if (spec.isZip) {
      if (process.platform === "win32") {
        try {
          execFileSync("tar", ["-xf", archivePath, "-C", tmpDir], { stdio: "inherit" });
        } catch {
          execFileSync("powershell", ["-NoProfile", "-Command",
            `Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory('${archivePath.replaceAll("'", "''")}', '${tmpDir.replaceAll("'", "''")}')`],
            { stdio: "inherit" });
        }
      } else {
        execFileSync("unzip", ["-oq", archivePath, "-d", tmpDir], { stdio: "inherit" });
      }
      // zip contains a single .exe (name may differ from the archive)
      const exe = readdirSync(tmpDir, { recursive: true }).find((f) => String(f).toLowerCase().endsWith(".exe"));
      extracted = exe ? join(tmpDir, String(exe)) : join(tmpDir, spec.archive.replace(/\.zip$/, ".exe"));
    } else {
      extracted = join(tmpDir, "clash-core-bin");
      execFileSync("sh", ["-c", `gzip -dc '${archivePath}' > '${extracted}'`], { stdio: "inherit" });
    }
    if (!existsSync(extracted)) throw new Error(`Expected binary not found: ${extracted}`);
    const staging = `${destPath}.tmp-${process.pid}`;
    copyFileSync(extracted, staging);
    if (!spec.isZip) chmodSync(staging, 0o755);
    renameSync(staging, destPath);
    writeFileSync(stampPath, `${CORE_VERSION}\n`, "utf8");
    console.log(`[clash-core] ready (v${CORE_VERSION}): ${destPath}`);
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function main() {
  const targets = parseTargetsArg(process.argv.slice(2));
  if (targets.length === 0) {
    console.log("[clash-core] no targets to fetch on this platform");
    return;
  }
  const binDir = resolve(process.cwd(), "src-tauri", "binaries");
  mkdirSync(binDir, { recursive: true });
  for (const target of targets) await fetchBinaryForTarget(target, binDir);
  if (process.platform === "darwin") {
    const arm = join(binDir, "clash-core-aarch64-apple-darwin");
    const x64 = join(binDir, "clash-core-x86_64-apple-darwin");
    const universal = join(binDir, "clash-core-universal-apple-darwin");
    if (existsSync(arm) && existsSync(x64)) {
      const tmp = `${universal}.tmp-${process.pid}`;
      execFileSync("lipo", ["-create", "-output", tmp, arm, x64], { stdio: "inherit" });
      chmodSync(tmp, 0o755);
      renameSync(tmp, universal);
      console.log(`[clash-core] ready (v${CORE_VERSION}): ${universal}`);
    }
  }
}

main().catch((err) => { console.error(err); process.exit(1); });
