#!/usr/bin/env node
/**
 * Keystone Release Manifest, Checksum & Ed25519 Signing Tool (zero dependencies, Node 20+).
 *
 * Usage:
 *   # 1. Generate an Ed25519 signing keypair for GitHub Actions:
 *   node scripts/generate-update-manifest.mjs --keygen
 *
 *   # 2. Stamp release version into Cargo.toml and desktop/src-tauri/tauri.conf.json:
 *   node scripts/generate-update-manifest.mjs --sync-version 0.2.0
 *
 *   # 3. Generate latest.json + SHA256SUMS.txt (and optional Ed25519 signatures):
 *   KEYSTONE_SIGNING_PRIVATE_KEY="..." node scripts/generate-update-manifest.mjs \
 *     --version 0.2.0 \
 *     --repo owner/keystone \
 *     --artifacts ./release-artifacts \
 *     --out ./release-artifacts \
 *     --notes-file ./RELEASE_NOTES.md
 */

import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const args = process.argv.slice(2);

function hasFlag(name) {
  return args.includes(name);
}

function getOpt(name, fallback = '') {
  const i = args.indexOf(name);
  if (i !== -1 && i + 1 < args.length) return args[i + 1];
  return fallback;
}

if (hasFlag('--help') || hasFlag('-h')) {
  console.log(`Keystone release helper

Commands:
  --keygen                     Generate an Ed25519 keypair for GitHub Actions signing
  --sync-version <semver>      Sync version into Cargo.toml, tauri.conf.json, and ui/package.json
  --next-version               Compute next semver release version from git tags & commits
  --version <semver>           Build latest.json + SHA256SUMS.txt from --artifacts dir

Next-version options:
  --initial <semver>           Initial version when no v* tags exist (default: 0.1.0-rc.1)
  --ref <git-ref>              Target git commit/ref (default: HEAD)
  --github-output <path>       Write version, tag, channel, prerelease, prev_tag outputs to file

Manifest options:
  --version <semver>           Release version (e.g. 0.2.0 or v0.2.0-beta.1)
  --repo <owner/repo>          GitHub repository slug
  --base-url <url>             Override download base URL (defaults to GitHub Release download URL)
  --artifacts <dir>            Directory containing built release binaries
  --out <dir>                  Output directory for latest.json and SHA256SUMS.txt (default: --artifacts)
  --channel <stable|beta>      Override channel (auto-detected from prerelease tag by default)
  --notes <text>               Inline release notes
  --notes-file <path>          Read release notes from markdown file
  --html-url <url>             Release page URL
  --write-sig-files            Also emit standalone .sig files (signatures are always embedded in latest.json)

Environment:
  KEYSTONE_SIGNING_PRIVATE_KEY Optional Ed25519 private key (PEM or base64 PKCS#8 DER)
`);
  process.exit(0);
}

// ---------------------------------------------------------------------------
// 1. Keypair generator
// ---------------------------------------------------------------------------
if (hasFlag('--keygen')) {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const privPem = privateKey.export({ type: 'pkcs8', format: 'pem' }).toString();
  const pubSpkiDer = publicKey.export({ type: 'spki', format: 'der' });
  // Extract raw 32-byte Ed25519 public key (last 32 bytes of 44-byte SPKI DER).
  const pubRawBase64 = pubSpkiDer.subarray(pubSpkiDer.length - 32).toString('base64');

  console.log('=== Keystone Ed25519 Release Signing Keypair ===\n');
  console.log('1) Add this as a GitHub Repository Secret named: KEYSTONE_SIGNING_PRIVATE_KEY\n');
  console.log(privPem.trim());
  console.log('\n2) Add this as a GitHub Repository Variable named: KEYSTONE_UPDATE_PUBKEY');
  console.log('   (and/or paste it into Keystone -> Settings -> General -> Updates -> Ed25519 public key)\n');
  console.log(pubRawBase64);
  console.log('');
  process.exit(0);
}

// ---------------------------------------------------------------------------
// 2. Sync version into Cargo.toml + tauri.conf.json + ui/package.json
// ---------------------------------------------------------------------------
const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/;

function parseSemver(raw) {
  const clean = String(raw || '').trim().replace(/^[vV]/, '');
  const m = clean.match(SEMVER_RE);
  if (!m) return null;
  const pre = m[4] ? m[4].split('.') : [];
  return {
    raw: clean,
    major: Number(m[1]),
    minor: Number(m[2]),
    patch: Number(m[3]),
    pre,
  };
}

function compareSemver(a, b) {
  if (a.major !== b.major) return a.major - b.major;
  if (a.minor !== b.minor) return a.minor - b.minor;
  if (a.patch !== b.patch) return a.patch - b.patch;
  if (!a.pre.length && !b.pre.length) return 0;
  if (!a.pre.length) return 1;
  if (!b.pre.length) return -1;
  const len = Math.max(a.pre.length, b.pre.length);
  for (let i = 0; i < len; i++) {
    const ai = a.pre[i];
    const bi = b.pre[i];
    if (ai === undefined) return -1;
    if (bi === undefined) return 1;
    const aNum = /^\d+$/.test(ai);
    const bNum = /^\d+$/.test(bi);
    if (aNum && bNum) {
      const diff = Number(ai) - Number(bi);
      if (diff !== 0) return diff;
    } else if (aNum !== bNum) {
      return aNum ? -1 : 1;
    } else if (ai !== bi) {
      return ai < bi ? -1 : 1;
    }
  }
  return 0;
}

function bumpSemver(base, commits) {
  // While on a prerelease series (e.g. 0.1.0-rc.1), stay on that series and increment the trailing counter.
  if (base.pre.length > 0) {
    const nextPre = [...base.pre];
    const last = nextPre[nextPre.length - 1];
    if (/^\d+$/.test(last)) {
      nextPre[nextPre.length - 1] = String(Number(last) + 1);
    } else {
      nextPre.push('1');
    }
    return `${base.major}.${base.minor}.${base.patch}-${nextPre.join('.')}`;
  }
  // For stable versions, derive SemVer bump from Conventional Commits (default: patch on every main push).
  let bump = 'patch';
  for (const msg of commits) {
    const lines = msg.split(/\r?\n/);
    const subject = (lines[0] || '').trim();
    if (/^[a-z]+(?:\([^)]+\))?!:/.test(subject) || /^BREAKING[ -]CHANGE:/m.test(msg)) {
      bump = 'major';
      break;
    }
    if (/^feat(?:\([^)]+\))?:/.test(subject)) {
      bump = 'minor';
    }
  }
  if (bump === 'major') return `${base.major + 1}.0.0`;
  if (bump === 'minor') return `${base.major}.${base.minor + 1}.0`;
  return `${base.major}.${base.minor}.${base.patch + 1}`;
}

function gitRun(gitArgs) {
  return execFileSync('git', gitArgs, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
}

function readCargoWorkspaceVersion() {
  const cargoPath = path.resolve('Cargo.toml');
  if (!fs.existsSync(cargoPath)) return null;
  const raw = fs.readFileSync(cargoPath, 'utf8');
  const m = raw.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  return m ? parseSemver(m[1]) : null;
}

if (hasFlag('--next-version')) {
  const ref = getOpt('--ref', 'HEAD');
  const initialRaw = getOpt('--initial', '0.1.0-rc.1').replace(/^[vV]/, '');
  const initial = parseSemver(initialRaw);
  if (!initial) {
    console.error(`Invalid --initial semver version: ${initialRaw}`);
    process.exit(1);
  }

  const allTagLines = gitRun(['tag', '-l', 'v*']).split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  const parsedTags = allTagLines
    .map((tag) => ({ tag, ver: parseSemver(tag) }))
    .filter((x) => x.ver !== null)
    .sort((a, b) => compareSemver(b.ver, a.ver));

  const headTags = gitRun(['tag', '--points-at', ref, '-l', 'v*']).split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  const existingHeadTag = headTags
    .map((tag) => ({ tag, ver: parseSemver(tag) }))
    .filter((x) => x.ver !== null)
    .sort((a, b) => compareSemver(b.ver, a.ver))[0];

  let version;
  let prevTag = '';
  if (existingHeadTag) {
    version = existingHeadTag.ver.raw;
    const prev = parsedTags.find((t) => t.tag !== existingHeadTag.tag);
    prevTag = prev ? prev.tag : '';
  } else if (parsedTags.length === 0) {
    const cargoVer = readCargoWorkspaceVersion();
    version = cargoVer && compareSemver(cargoVer, initial) >= 0 ? cargoVer.raw : initial.raw;
  } else {
    const latest = parsedTags[0];
    prevTag = latest.tag;
    const cargoVer = readCargoWorkspaceVersion();
    if (cargoVer && compareSemver(cargoVer, latest.ver) > 0) {
      version = cargoVer.raw;
    } else {
      const logOut = gitRun(['log', `${latest.tag}..${ref}`, '--format=%B%x1e', '--no-merges']);
      const commits = logOut.split('\x1e').map((s) => s.trim()).filter(Boolean);
      version = bumpSemver(latest.ver, commits);
    }
  }

  const tag = `v${version}`;
  const isPre = version.includes('-');
  const channel = isPre ? 'beta' : 'stable';
  const prerelease = isPre ? 'true' : 'false';

  const ghOut = getOpt('--github-output');
  if (ghOut) {
    const lines = [
      `version=${version}`,
      `tag=${tag}`,
      `channel=${channel}`,
      `prerelease=${prerelease}`,
      `prev_tag=${prevTag}`,
    ].join('\n') + '\n';
    fs.appendFileSync(ghOut, lines, 'utf8');
  }
  console.log(JSON.stringify({ version, tag, channel, prerelease: isPre, prev_tag: prevTag }));
  process.exit(0);
}

const syncVer = getOpt('--sync-version');
if (syncVer) {
  const clean = syncVer.trim().replace(/^[vV]/, '');
  if (!SEMVER_RE.test(clean)) {
    console.error(`Invalid semver version: ${syncVer}`);
    process.exit(1);
  }
  const cargoPath = path.resolve('Cargo.toml');
  if (fs.existsSync(cargoPath)) {
    const raw = fs.readFileSync(cargoPath, 'utf8');
    const updated = raw.replace(
      /(\[workspace\.package\][\s\S]*?^\s*version\s*=\s*")[^"]+(")/m,
      `$1${clean}$2`
    );
    if (updated === raw && !raw.includes(`version = "${clean}"`)) {
      console.error('Could not locate [workspace.package] version in Cargo.toml');
      process.exit(1);
    }
    fs.writeFileSync(cargoPath, updated, 'utf8');
    console.log(`Synced Cargo.toml -> ${clean}`);
  }
  const tauriPath = path.resolve('desktop/src-tauri/tauri.conf.json');
  if (fs.existsSync(tauriPath)) {
    const cfg = JSON.parse(fs.readFileSync(tauriPath, 'utf8'));
    // Tauri v2 requires numeric major.minor.patch(-pre)
    cfg.version = clean;
    fs.writeFileSync(tauriPath, JSON.stringify(cfg, null, 2) + '\n', 'utf8');
    console.log(`Synced desktop/src-tauri/tauri.conf.json -> ${clean}`);
  }
  const uiPkgPath = path.resolve('ui/package.json');
  if (fs.existsSync(uiPkgPath)) {
    const pkg = JSON.parse(fs.readFileSync(uiPkgPath, 'utf8'));
    pkg.version = clean;
    fs.writeFileSync(uiPkgPath, JSON.stringify(pkg, null, 2) + '\n', 'utf8');
    console.log(`Synced ui/package.json -> ${clean}`);
  }
  process.exit(0);
}

// ---------------------------------------------------------------------------
// 3. Manifest, checksums & signature generation
// ---------------------------------------------------------------------------
const rawVersion = getOpt('--version');
if (!rawVersion) {
  console.error('Missing --version <semver> (run with --help for usage)');
  process.exit(1);
}
const version = rawVersion.trim().replace(/^[vV]/, '');
const tag = `v${version}`;
const repo = getOpt('--repo', process.env.GITHUB_REPOSITORY || '').trim();
const artifactsDir = path.resolve(getOpt('--artifacts', './release-artifacts'));
const outDir = path.resolve(getOpt('--out', artifactsDir));
const baseUrl = getOpt(
  '--base-url',
  repo ? `https://github.com/${repo}/releases/download/${tag}` : ''
).replace(/\/+$/, '');
const htmlUrl = getOpt('--html-url', repo ? `https://github.com/${repo}/releases/tag/${tag}` : '');
const channel = getOpt('--channel', version.includes('-') ? 'beta' : 'stable');
let notes = getOpt('--notes', '');
const notesFile = getOpt('--notes-file', '');
if (!notes && notesFile && fs.existsSync(notesFile)) {
  notes = fs.readFileSync(notesFile, 'utf8').trim();
}

if (!fs.existsSync(artifactsDir)) {
  console.error(`Artifacts directory does not exist: ${artifactsDir}`);
  process.exit(1);
}
if (!baseUrl) {
  console.error('Provide --repo <owner/repo> or --base-url <url>');
  process.exit(1);
}

function loadPrivateKey() {
  const raw = (process.env.KEYSTONE_SIGNING_PRIVATE_KEY || '').trim();
  if (!raw) return null;
  if (raw.includes('BEGIN PRIVATE KEY')) {
    return crypto.createPrivateKey({ key: raw, format: 'pem' });
  }
  const der = Buffer.from(raw.replace(/\s+/g, ''), 'base64');
  return crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
}

const privateKey = loadPrivateKey();

const writeSigFiles = hasFlag('--write-sig-files');

function detectPlatforms(filename) {
  const lc = filename.toLowerCase();
  if (lc.includes('windows-x86_64') || lc.includes('win64') || (lc.includes('windows') && lc.endsWith('-setup.exe'))) {
    return ['windows-x86_64'];
  }
  if (lc.includes('windows-aarch64') || lc.includes('windows-arm64')) return ['windows-aarch64'];
  if (lc.includes('darwin-aarch64') || lc.includes('macos-arm64') || lc.includes('macos-aarch64')) {
    return ['darwin-aarch64'];
  }
  if (lc.includes('darwin-x86_64') || lc.includes('macos-x64') || lc.includes('macos-x86_64') || lc.includes('macos-intel')) {
    return ['darwin-x86_64'];
  }
  if (lc.includes('universal') || (lc.includes('macos') && lc.endsWith('.dmg'))) {
    return ['darwin-aarch64', 'darwin-x86_64'];
  }
  if (lc.includes('linux-x86_64') || lc.includes('linux-x64') || (lc.includes('linux') && (lc.endsWith('.deb') || lc.endsWith('.appimage')))) {
    return ['linux-x86_64'];
  }
  if (lc.includes('linux-aarch64') || lc.includes('linux-arm64')) return ['linux-aarch64'];
  return [];
}

const entries = fs.readdirSync(artifactsDir, { withFileTypes: true });
const files = entries
  .filter((e) => e.isFile())
  .map((e) => e.name)
  .filter((name) => {
    const lc = name.toLowerCase();
    return (
      lc !== 'latest.json' &&
      lc !== 'sha256sums.txt' &&
      !lc.endsWith('.sig') &&
      !lc.endsWith('.sha256')
    );
  })
  .sort();

const platforms = {};
const checksumLines = [];

for (const name of files) {
  const full = path.join(artifactsDir, name);
  const bytes = fs.readFileSync(full);
  const sha256 = crypto.createHash('sha256').update(bytes).digest('hex');
  checksumLines.push(`${sha256}  ${name}`);

  let signature = '';
  if (privateKey) {
    signature = crypto.sign(null, bytes, privateKey).toString('base64');
    if (writeSigFiles) {
      fs.writeFileSync(path.join(outDir, `${name}.sig`), signature + '\n', 'utf8');
    }
  }

  const matchedPlatforms = detectPlatforms(name);
  if (matchedPlatforms.length === 0) continue;

  const lc = name.toLowerCase();
  const url = `${baseUrl}/${encodeURIComponent(name)}`;

  for (const platform of matchedPlatforms) {
    if (!platforms[platform]) platforms[platform] = {};
    if (
      lc.includes('desktop') ||
      lc.includes('setup') ||
      lc.endsWith('.msi') ||
      lc.endsWith('.dmg') ||
      lc.endsWith('.deb') ||
      lc.endsWith('.appimage')
    ) {
      const kind = lc.includes('setup') || lc.endsWith('.msi')
        ? 'nsis'
        : lc.endsWith('.dmg')
          ? 'dmg'
          : lc.endsWith('.deb')
            ? 'deb'
            : lc.endsWith('.appimage')
              ? 'appimage'
              : 'portable';
      // Prefer proper installers when present, falling back to portable binaries.
      if (!platforms[platform].url || (kind !== 'portable' && platforms[platform].kind === 'portable')) {
        platforms[platform].name = name;
        platforms[platform].url = url;
        platforms[platform].sha256 = sha256;
        platforms[platform].size = bytes.length;
        platforms[platform].kind = kind;
        if (signature) platforms[platform].signature = signature;
      }
    } else if (
      lc.startsWith('keystone') &&
      !lc.endsWith('.dmg') &&
      !lc.endsWith('.app') &&
      !lc.endsWith('.zip') &&
      !lc.endsWith('.tar.gz') &&
      !lc.endsWith('.deb') &&
      !lc.endsWith('.rpm') &&
      !lc.endsWith('.appimage')
    ) {
      platforms[platform].cli_url = url;
      platforms[platform].cli_sha256 = sha256;
      if (signature) platforms[platform].cli_signature = signature;
    }
  }
}

// If a platform only built the CLI binary, promote it to primary `url` too.
for (const [plat, info] of Object.entries(platforms)) {
  if (!info.url && info.cli_url) {
    info.url = info.cli_url;
    info.sha256 = info.cli_sha256;
    info.kind = 'portable';
    if (info.cli_signature) info.signature = info.cli_signature;
  }
}

const manifest = {
  version,
  channel,
  pub_date: new Date().toISOString(),
  notes,
  html_url: htmlUrl,
  platforms,
};

fs.mkdirSync(outDir, { recursive: true });
const manifestPath = path.join(outDir, 'latest.json');
const sumsPath = path.join(outDir, 'SHA256SUMS.txt');
fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + '\n', 'utf8');
fs.writeFileSync(sumsPath, checksumLines.join('\n') + (checksumLines.length ? '\n' : ''), 'utf8');

console.log(`Generated ${manifestPath} (${Object.keys(platforms).length} platform(s), signed=${Boolean(privateKey)})`);
console.log(`Generated ${sumsPath} (${checksumLines.length} file(s))`);
