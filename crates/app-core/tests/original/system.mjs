// SPDX-License-Identifier: AGPL-3.0-only
// The original's side of system.rs.
import { EventEmitter } from 'node:events';
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { ControllerPairing } from 'ORIGINAL/src/main/controller-pairing.ts';
import { pairNewController } from 'ORIGINAL/src/main/pair-flow.ts';
import { EvdevInputReader, findDualSenseEventNode } from 'ORIGINAL/src/main/evdev-input-reader.ts';
import { GameArtworkStore } from 'ORIGINAL/src/main/game-artwork.ts';
import * as games from 'ORIGINAL/src/main/installed-games.ts';
import { steamInputTakesOverController } from 'ORIGINAL/src/main/steam-input.ts';
import { installedPackageVersion } from 'ORIGINAL/src/main/package-upgrade-watcher.ts';
import { parseProgressLine } from 'ORIGINAL/src/main/setup-service.ts';
import { buildSupportReport, maskBluetoothAddresses } from 'ORIGINAL/src/main/support-report.ts';
import { recolorMarkForLightTaskbar } from 'ORIGINAL/src/main/tray-icon-theme.ts';
import { trayMenuTemplate } from 'ORIGINAL/src/main/tray-menu.ts';
import { compareVersions } from 'ORIGINAL/src/main/update-checker.ts';
import { UpdateService, decideRebuild, isCheckDue, isNixOS } from 'ORIGINAL/src/main/update-service.ts';
import * as vds from 'ORIGINAL/src/main/vds-control.ts';
import { VdsdCompanionTransport } from 'ORIGINAL/src/main/vdsd-companion-transport.ts';

export async function dialog({ chunks }) {
  const stdout = new EventEmitter();
  let written = '';
  // The original goes on reading what came with its last line.
  let ended = false;
  const child = Object.assign(new EventEmitter(), {
    stdout, stderr: new EventEmitter(), kill() {},
    stdin: { write: (text) => { written += text; }, end() { ended = true; } }
  });
  const pairing = new ControllerPairing(() => child);
  const stages = [];
  let outcome = null;
  pairing.on('progress', (stage) => ended || stages.push(stage));
  pairing.start().then((result) => { outcome = result; });
  for (const chunk of chunks) stdout.emit('data', Buffer.from(chunk));
  await new Promise(setImmediate);
  const result = [written, stages, outcome];
  if (!outcome) pairing.cancel();
  return result;
}

export async function flow({ before, switching, ready, outcome, fail }) {
  const steps = [];
  const status = async () => {
    steps.push('status');
    const now = before && { ...before, switching: switching > 0 };
    switching -= 1;
    return { bluetooth: now };
  };
  try {
    const { result } = await pairNewController({
      status,
      setMode: async (mode) => { steps.push(mode); if (fail === mode) throw new Error('refused'); },
      pair: async () => { steps.push('pair'); return outcome; },
      attach: async (address) => { steps.push(address); if (fail === 'attach') throw new Error('refused'); },
      adapterReady: async () => { steps.push('ready'); return ready.length > 1 ? ready.shift() : ready[0]; },
      progress: (stage) => steps.push(`stage ${stage}`),
      sleep: async (ms) => { steps.push(ms); }
    });
    return [steps, result];
  } catch (error) {
    return [steps, error.message];
  }
}

export function input({ chunks }) {
  const stream = new EventEmitter();
  const reader = new EvdevInputReader({ devicePath: 'x', openStream: () => stream });
  const states = [];
  reader.on('input', (s) => states.push([s.l2, s.r2, s.lx, s.ly, [...s.buttons].sort()]));
  reader.start();
  for (const chunk of chunks) stream.emit('data', Buffer.from(chunk));
  return states;
}

export const inputNode = ({ folder }) => findDualSenseEventNode(folder);

export function installed({ roots }) {
  return new games.InstalledGamesScanner(roots).scan().games;
}

export const names = ({ names }) => names.map((name) => [
  games.suggestGameTitleFromExecutable(name), games.isLikelyJunkCandidate(name), games.normalizeGameTitle(name)
]);

export const steam = ({ home, root }) => steamInputTakesOverController(
  home, { proc: `${root}/proc`, sys: `${root}/sys`, dev: `${root}/dev` }
);

export async function artwork({ folder, steps }) {
  let replies = [];
  let asked = [];
  const store = new GameArtworkStore(folder, async (url, options) => {
    asked.push([url, options.headers?.Authorization ?? null]);
    const [status, body] = replies.shift();
    return new Response(body, { status });
  });
  const results = [];
  for (const [step, args, answers] of steps) {
    replies = [...answers];
    asked = [];
    let result;
    try {
      if (step === 'find') {
        // As main.ts does it.
        const [key, id, term] = args;
        result = await store.autoFetchKeyless(id, term).catch(() => null);
        if (!result && key) result = await store.autoFetch(key, id, term);
      } else if (step === 'remove') {
        store.remove(...args);
        result = null;
      } else {
        result = await store[step](...args);
      }
    } catch (error) {
      result = { error: error instanceof SyntaxError ? 'syntax' : error.message };
    }
    results.push([result, asked, store.dataUrls()]);
  }
  rmSync(folder, { recursive: true });
  return results;
}

export async function daemon({ socket, step, args }) {
  process.env.VDSD_SOCKET = socket;
  try {
    if (step === 'transport') {
      const transport = await VdsdCompanionTransport.open();
      const report = await transport.getFeatureReport(args[0]);
      await transport.sendFeatureReport(args[1]);
      return report;
    }
    return (await vds[step](...args)) ?? null;
  } catch (error) {
    return { error: error instanceof SyntaxError ? 'syntax' : error.message.replace('companion request', 'request') };
  }
}

export const hint = ({ groups, user, session }) => vds.vdsSocketAccessHint(groups, user, session);

export function tray({ snapshot, vdsd }) {
  const actions = [];
  const record = (name) => (...args) => actions.push([name, args]);
  const menu = trayMenuTemplate(snapshot, {
    open: record('Open'), quit: record('Quit'), selectProfile: record('selectControllerProfile'),
    setPersona: record('setHostPersonaMode'), setMicrophone: record('setDuplexMicEnabled'),
    turnOffController: record('sleepController')
  }, { appName: 'OpenDS5', vdsd });
  const entry = (item) => {
    actions.length = 0;
    item.click?.();
    return [item.label ?? '', item.enabled ?? item.type !== 'separator', item.type ?? null, item.checked ?? null,
      actions[0] ?? null, (item.submenu ?? []).map(entry)];
  };
  return menu.map(entry);
}

export const darken = ({ pixels }) => [...recolorMarkForLightTaskbar(Buffer.from(pixels))];

export function report(request) {
  const report = buildSupportReport({ ...request.input, now: new Date(request.input.now) });
  return [report, maskBluetoothAddresses(request.text)];
}

export const setupLines = ({ lines }) => lines.map(parseProgressLine);
export const versions = ({ pairs }) => pairs.map(([a, b]) => Math.sign(compareVersions(a, b)));
export const nixos = ({ texts }) => texts.map((text) => isNixOS(() => text));
export const reinstall = ({ input }) => decideRebuild(input).kind;
export const checkDue = ({ times }) => times.map(([last, now]) => isCheckDue(last, now));

/** The whole update, with the real files but without the internet. */
export async function update({ kind, app, current, release, status, body, sum, stop, skipped, recorded, bundle, installed, exit, events, upgraded }) {
  const states = [];
  const setup = { install: async (event) => { events.forEach(event); return exit; } };
  process.env.APPIMAGE = kind === 'appimage' ? app : '';
  const service = new UpdateService(current, setup, (state) => states.push(state), {
    platform: kind === 'windows' ? 'win32' : 'linux', isNixOS: () => kind === 'nixos',
    windowsInstallerPath: (version) => `${app}/OpenDS5-Companion-Setup-${version}.exe`,
    driverBundleRoot: () => bundle, installedDriverVersion: () => installed
  });
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (url) => {
    if (String(url).includes('api.github.com')) return new Response(release, { status });
    if (String(url).endsWith('.sha256')) return new Response(sum);
    const parts = [body.slice(0, 5), body.slice(5)].map((part) => new TextEncoder().encode(part));
    return new Response(new ReadableStream({
      pull(controller) {
        if (stop && parts.length === 1) controller.error(new Error('lost'));
        else if (parts.length) controller.enqueue(parts.shift());
        else controller.close();
      }
    }), { headers: { 'content-length': String(body.length) } });
  };
  const hash = await service.rebuildIfNeeded(recorded);
  await service.check(skipped);
  const failed = service.checkFailed();
  if (upgraded) service.packageUpgraded('9.9.9');
  await service.start();
  globalThis.fetch = realFetch;
  const installer = service.verifiedWindowsInstaller();
  const read = (file) => { try { return readFileSync(file, 'utf8'); } catch { return null; } };
  const content = read(installer ?? app);
  service.cleanStaleDownload();
  return [states, hash, failed, installer, content];
}

export const packageVersions = ({ folders }) => folders.map(installedPackageVersion);

/** The helper script, whose functions are not exported. */
export async function haptics({ script, file, configs, samples }) {
  const source = readFileSync(script, 'utf8').replace(/^main\(\)\.catch.*$/m, '')
    + '\nexport { HapticsProcessor, buildHapticsTestWave, isBridgeSink };';
  writeFileSync(file, source);
  const helper = await import(pathToFileURL(file));
  const processor = new helper.HapticsProcessor(configs[0]);
  const output = [];
  for (const [index, config] of configs.entries()) {
    if (index > 0) processor.setConfig(config);
    output.push(...processor.process(new Float32Array(samples)));
  }
  return [output, [...helper.buildHapticsTestWave(configs[0].gainPercent)].filter((_, index) => index % 1201 === 2)];
}
