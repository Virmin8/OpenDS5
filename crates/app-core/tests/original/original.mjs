// SPDX-License-Identifier: AGPL-3.0-only
// Answers the questions of original.rs with the app's original TypeScript:
// one JSON request per line in, one JSON answer per line out.
import * as bridge from './bridge.mjs';
import * as system from './system.mjs';
import * as p from 'ORIGINAL/src/shared/protocol.ts';
import * as t from 'ORIGINAL/src/shared/trigger-profiles.ts';
import { ModifierEvaluator } from 'ORIGINAL/src/shared/trigger-modifier-eval.ts';
import { StateSwitcher } from 'ORIGINAL/src/shared/trigger-state-switcher.ts';
import { describeCapabilities } from 'ORIGINAL/src/shared/profile-capabilities.ts';
import { createBackup, parseBackup, stageRestore, applyPendingRestore } from 'ORIGINAL/src/main/settings-backup.ts';
import { BatteryEstimator } from 'ORIGINAL/src/main/battery-estimator.ts';
import { GameSettingsCoordinator } from 'ORIGINAL/src/main/game-settings-coordinator.ts';
import { GameWatcher, listCandidateGameProcesses, listWindowsCandidateGameProcesses } from 'ORIGINAL/src/main/game-watcher.ts';
import { ProfileLibrary } from 'ORIGINAL/src/main/profile-library.ts';
import { SignalWatch } from 'ORIGINAL/src/main/signal-watch.ts';
import { TriggerProfileEngine } from 'ORIGINAL/src/main/trigger-profile-engine.ts';
import { TriggerProfileStore } from 'ORIGINAL/src/main/trigger-profile-store.ts';
import * as w from 'ORIGINAL/src/main/window-state.ts';
import { SettingsStore } from 'ORIGINAL/src/main/settings-store.ts';
import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const parsers = {
  status: p.parseStatusReport,
  ack: p.parseAckReport,
  ackOlder: (report) => p.parseAckReport(report, { allowProtocolMismatch: true }),
  audioDebug: p.parseAudioDebugReport,
  audioStats: p.parseAudioStatsReport,
  audioStatus: p.parseAudioStatusReport,
  triggerTrace: p.parseTriggerTraceReport,
  feedbackTrace: p.parseFeedbackTraceReport
};

const handlers = {
  parse: ({ kind, report }) => {
    try {
      return { ok: parsers[kind](report) };
    } catch (error) {
      return { error: error.message };
    }
  },
  command: ({ id, sequence, value, payload, minor }) =>
    p.buildCommandReport(id, sequence, value, payload, { protocolMinor: minor }),
  ack: ({ result }) => [p.ackResultName(result), p.ackUserMessage(result)],
  chords: ({ chords }) =>
    p.buildChordBindingsPayload(chords.map(([starter, button]) => ({ starter, button }))),
  buttons: () => p.REMAP_BUTTON_IDS.map((id) => [
    id, p.remapButtonIdValue(id), p.isChordAssignableButtonId(id),
    p.CHORD_STARTER_IDS.map((starter) => p.isChordBindingAllowed(starter, id))
  ]),
  validate: ({ profile }) => {
    const result = t.validateTriggerProfile(profile);
    return result.ok
      ? { ok: result.profile, describe: describeCapabilities(result.profile) }
      : { error: result.error };
  },
  id: ({ name, existing }) => [t.slugifyTriggerProfileName(name), t.uniqueTriggerProfileId(name, existing)],
  play: ({ profile, inputs, select }) => {
    const switcher = new StateSwitcher();
    const evaluator = new ModifierEvaluator();
    const show = () => [switcher.activeIndex, switcher.activeStateName, switcher.hasRules()];
    switcher.setProfile(profile);
    evaluator.setProfile(profile);
    const steps = inputs.map((input) => {
      const state = { ...input, buttons: new Set(input.buttons) };
      return [switcher.update(state), evaluator.update(state), show()];
    });
    return [steps, select.map((name) => [switcher.select(name), show(), switcher.activeTriggers])];
  }
};

handlers.settings = ({ file, steps }) => {
  writeFileSync(join(folder, 'settings.json'), file);
  const store = new SettingsStore(folder);
  const realNow = Date.now;
  let now = 1_700_000_000_000;
  Date.now = () => (now += 1);
  try {
    const settings = [store.get(), ...steps.map(([method, ...args]) => store[method](...args))];
    const saved = steps.length ? JSON.parse(readFileSync(join(folder, 'settings.json'), 'utf8')) : null;
    return [settings, saved];
  } finally {
    Date.now = realNow;
  }
};

const at = (time, work) => {
  const realNow = Date.now;
  Date.now = () => time;
  try {
    return work();
  } finally {
    Date.now = realNow;
  }
};
const attempt = (work) => {
  try {
    return { ok: work() };
  } catch (error) {
    return { error: error.message };
  }
};
/** Every file below a folder, as text. */
const tree = (root) => Object.fromEntries(readdirSync(root, { recursive: true, withFileTypes: true })
  .filter((entry) => entry.isFile())
  .map((entry) => join(entry.parentPath, entry.name))
  .map((path) => [path.slice(root.length + 1), readFileSync(path, 'utf8')]));
const emptyFolder = (name, files = {}) => {
  const root = join(folder, name);
  rmSync(root, { recursive: true, force: true });
  mkdirSync(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, path, '..'), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
};

handlers.battery = ({ learned, readings }) => {
  const estimator = new BatteryEstimator(learned);
  return readings.map(([percent, now]) => {
    const reading = { connected: true, charging: false, percent };
    return [estimator.update(reading, now), estimator.minutesLeft(reading, now), estimator.getState()];
  });
};
handlers.signal = ({ readings }) => {
  const watch = new SignalWatch();
  return readings.map(([dbm, now]) => watch.update({ connected: true, dbm }, now));
};
handlers.window = ({ rect: [x, y, width, height], area: [ax, ay, aw, ah], minimum: [mw, mh], scale }) => {
  const area = { x: ax, y: ay, width: aw, height: ah };
  const rect = { x, y, width, height };
  const list = (r) => r && [r.x, r.y, r.width, r.height];
  const size = w.defaultWindowSize(scale, area, mw, mh);
  return [list(w.resolveWindowBounds(rect, area, mw, mh)), [size.width, size.height]];
};
handlers.candidates = ({ processes, windows }) => windows
  ? listWindowsCandidateGameProcesses(processes.map(([name, , exePath]) => ({ name, exePath })))
  : listCandidateGameProcesses(() => processes.map(([comm, argv0Basename, exePath]) => ({ comm, argv0Basename, exePath })));
handlers.backup = ({ backup, before }) => {
  const root = emptyFolder('backup', before);
  const created = createBackup(root, '1.2.3', new Date(1_790_000_000_123));
  const parsed = attempt(() => parseBackup(JSON.stringify(backup)));
  if (!parsed.ok) return [created, parsed.error, null];
  stageRestore(root, parsed.ok);
  applyPendingRestore(root);
  return [created, null, tree(root)];
};
handlers.store = ({ files, steps }) => {
  const root = emptyFolder('store', files);
  const store = new TriggerProfileStore(root);
  const warn = console.warn;
  console.warn = () => {};
  const results = steps.map(([method, ...args], i) => [
    at(1_000 + i, () => attempt(() => store[method](...args))), store.list()
  ]);
  console.warn = warn;
  return [store.loadEngineState(), results, Object.keys(tree(root)).sort()];
};
handlers.library = async ({ replies }) => {
  const root = emptyFolder('library');
  const results = [];
  for (const [index, native] of replies) {
    const fetch = async (url) => {
      const text = url.endsWith('native.json') ? native : index;
      return { ok: text !== null, status: 404, text: async () => text };
    };
    const { error, ...catalog } = await new ProfileLibrary(root, fetch).getCatalog();
    results.push([{ ...catalog, fetchedAtMs: catalog.fetchedAtMs && 1 }, error !== undefined]);
  }
  return results;
};
handlers.engine = async ({ profiles, steps }) => {
  const store = new TriggerProfileStore(emptyFolder('engine'));
  const put = (profile) => writeFileSync(join(folder, 'engine', `${profile.id}.json`), JSON.stringify(profile));
  profiles.forEach(put);
  let now = 1_000_000;
  let running = [];
  let calls = [];
  let failing = false;
  const watcher = new GameWatcher({ listProcesses: () => running });
  const reader = Object.assign(new EventEmitter(), { start() {}, stop() {} });
  const call = (entry) => {
    if (failing) throw new Error('no controller');
    calls.push(entry);
  };
  const effect = async ({ target, ...spec }) => {
    if (spec.mode === 'feedback' || spec.mode === 'vibration') delete spec.wallPercent;
    call([target, spec]);
  };
  const engine = new TriggerProfileEngine({
    store, watcher, reader,
    sink: {
      applyAdaptiveTriggerEffect: effect,
      applyAdaptiveTriggerEffectV2: effect,
      resetAdaptiveTriggers: async () => call('reset')
    }
  });
  engine.on('stickSample', (sample) => calls.push(sample));
  engine.refreshProfiles();
  const realNow = Date.now;
  Date.now = () => now;
  let pollAt = null;
  const settled = async () => {
    for (let chain; chain !== engine.writeChain;) {
      chain = engine.writeChain;
      await chain;
      await null;
    }
  };
  const results = [];
  for (const [step, arg, fail] of steps) {
    calls = [];
    failing = fail === true;
    let failed = false;
    try {
      if (step === 'running') running = arg;
      else if (step === 'profile') { put(arg); engine.refreshProfiles(); }
      else if (step === 'delete') { store.delete(arg); engine.refreshProfiles(); }
      else if (step === 'input') { now += 4; reader.emit('input', { ...arg, buttons: new Set(arg.buttons) }); }
      else if (step === 'tick') {
        now += arg;
        if (pollAt !== null && now >= pollAt) { pollAt = now + 2000; watcher.poll(false); }
      } else {
        if (step === 'setEnabled') pollAt = arg ? pollAt ?? now + 2000 : null;
        await engine[step](arg);
      }
    } catch {
      failed = true;
    }
    await settled();
    results.push([calls, engine.getStatus(), failed]);
  }
  watcher.stop();
  Date.now = realNow;
  return results;
};
handlers.games = async ({ saved, linked, owned, selections, steps }) => {
  const root = emptyFolder('games', { 'game-settings-state.json': saved });
  let calls = [];
  let failing = false;
  const select = (key) => async (id) => {
    if (failing) throw new Error('no controller');
    calls.push([key, id]);
    selections[key] = id;
  };
  const coordinator = new GameSettingsCoordinator({
    getSelections: () => ({ ...selections }),
    hasGameSettings: (id) => owned.includes(id),
    linkedControllerProfileId: (id) => linked[id] ?? null,
    ensureGameSettings: async (id, name) => { calls.push(['ensure', id, name]); owned.push(id); },
    selectControllerProfile: select('controllerProfileId'),
    selectButtonRemappingProfile: select('buttonRemappingProfileId')
  }, root);
  const results = [];
  for (const [step, args, fail] of steps) {
    calls = [];
    failing = fail;
    if (step === 'select') selections[args[0]] = args[1];
    else if (step === 'link') { linked[args[0]] = args[1]; await coordinator.refresh().catch(() => {}); }
    else await Promise.resolve(coordinator[step](...args)).catch(() => {});
    await coordinator.chain;
    results.push([calls, coordinator.getStatus(), attempt(() => JSON.parse(readFileSync(join(root, 'game-settings-state.json'), 'utf8'))).ok ?? null]);
  }
  return results;
};

handlers.bridge = (request) => bridge.play(
  request, folder, (file) => writeFileSync(join(folder, 'settings.json'), file)
);

Object.assign(handlers, system);

const folder = mkdtempSync(join(tmpdir(), 'opends5-original-'));
process.on('exit', () => rmSync(folder, { recursive: true, force: true }));

for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  process.stdout.write(JSON.stringify(await handlers[request.op](request)) + '\n');
}
