// SPDX-License-Identifier: AGPL-3.0-only
// Runs the original BridgeService with a scripted controller. bridge.rs has
// the same controller for the port.
import { BridgeService } from 'ORIGINAL/src/main/bridge-service.ts';
import { MockCompanionTransport } from 'ORIGINAL/src/main/mock-companion-transport.ts';
import { SettingsStore } from 'ORIGINAL/src/main/settings-store.ts';
import { spawned } from 'node:child_process';
import { hid } from 'node-hid';
import { EventEmitter } from 'node:events';

const u16 = (report, at) => report[at] | report[at + 1] << 8;

class Device {
  revision = 1;
  ack = [];
  sent = [];
  event = 0;
  world = { present: true, path: 'mock://a', unreadable: 0, unwritable: false, refused: {}, stuck: [], stale: false, status: {}, audio: {} };

  open() {
    if (!this.world.present) throw new Error('no device');
    const device = this;
    return Object.assign(new EventEmitter(), {
      path: this.world.path,
      getFeatureReport: async (id) => device.get(id),
      sendFeatureReport: async (report) => device.send([...report]),
      close() {}
    });
  }

  report(id, patches) {
    const report = new Array(64).fill(0);
    report.splice(0, 7, id, 0x44, 0x53, 0x35, 0x42, 1, 16);
    for (const [at, byte] of Object.entries(patches)) report[at] = byte;
    return report;
  }

  get(id) {
    if (!this.world.present || this.world.unreadable === id) throw new Error('read failed');
    if (id === 1) return this.report(1, { 17: this.revision & 255, 18: this.revision >> 8, ...this.world.status });
    if (id === 3) return this.report(3, this.ack);
    if (id === 8) return this.report(8, this.world.audio);
    return [4, this.event, ...new Array(62).fill(0)];
  }

  send(report) {
    if (!this.world.present || this.world.unwritable) throw new Error('write failed');
    this.sent.push(report);
    const [command, sequence] = [report[7], report[8]];
    const { refused, stuck, stale, status } = this.world;
    const result = refused[command] ?? 0;
    if (result === 0 && !stuck.includes(command)) this.revision = this.revision + 1 & 0xffff;
    if (result === 0) {
      if (command === 0x21) status[48] = report[9];
      if (command === 0x1b) status[51] = report[9];
      if (command === 0x08) [status[31], status[32], status[33], status[34]] = [report[11], report[12], report[13], report[9]];
      if (command === 0x09) status[59] = report[9];
    }
    this.ack = { 7: command, 8: stale ? sequence ^ 1 : sequence, 9: result, 11: this.revision & 255, 12: this.revision >> 8 };
  }
}

// Electron only logs what a failing shortcut throws.
process.on('unhandledRejection', () => {});

export async function play({ vdsd, file, steps }, folder, writeSettings) {
  writeSettings(file);
  process.env.OPENDS5_VDSD = vdsd ? '1' : '0';
  const device = new Device();
  let now = 1_700_000_000_000;
  let toasts = [];
  let muted = [];
  let outputs = [];
  let output = {};
  let wish = null;
  const real = { now: Date.now, setTimeout: globalThis.setTimeout, open: MockCompanionTransport.open };
  Date.now = () => now;
  // The only timer that matters mutes the microphone once more.
  globalThis.setTimeout = () => 0;
  MockCompanionTransport.open = async () => device.open();
  hid.list = [];

  const service = new BridgeService(new SettingsStore(folder), {
    vdsMicSwitch: vdsd,
    setLinuxMicMuted: async (value) => muted.push(value)
  });
  service.on('toast', ({ title, body }) => toasts.push([title, body]));
  service.getDefaultRenderEndpointStatus = async () => ({ isBridgeEndpoint: output.isBridge, deviceName: '' });
  service.setDefaultRenderBridgeEndpoint = async (persona) => {
    outputs.push(persona);
    if (output.fails) throw new Error('not there');
  };
  const engine = service.systemAudioHapticsEngine;
  engine.stop = async () => { wish = null; };
  // The original takes a changed setting for the end of the bypass. In the
  // port, as with the real helper, only a status line ends it.
  let bypassed = false;
  engine.start = async (config, persona) => {
    wish = { ...config, persona };
    bypassed = service.systemAudioHapticsPassthroughActive;
    service.systemAudioHapticsPassthroughActive = false;
  };
  const update = service.updateSystemAudioHapticsEngine.bind(service);
  service.updateSystemAudioHapticsEngine = async () => {
    await update();
    if (bypassed) service.systemAudioHapticsPassthroughActive = true;
    bypassed = false;
  };
  const settle = async () => {
    for (let i = 0; i < 3; i += 1) await new Promise(setImmediate);
  };

  const act = async ([kind, ...args]) => {
    if (kind === 'poll') {
      const applied = service.reappliedSessionKey;
      const failed = await service.poll().then(() => false, (error) => service.publishError(error) ?? true);
      await settle();
      // The original means to retry lost haptics here, but never does.
      const ready = applied !== null && applied === service.sessionKey && service.snapshot.state !== 'incompatible'
        && service.snapshot.status?.controllerConnected;
      if (!failed && ready && !wish && !service.systemAudioHapticsPassthroughActive) {
        await service.updateSystemAudioHapticsEngine();
      }
    } else if (kind === 'event') {
      [device.event] = args;
      await service.pollShortcutEvent();
      device.event = 0;
    } else if (kind === 'haptics') {
      if (wish) engine.emit('status', args[0]);
      await settle();
      if (wish && args[0].includes('route-changed')) engine.emit('status', 'status: recording-started');
    } else if (kind === 'effect') {
      const [{ ...effect }, target] = args;
      if (effect.mode !== 'weapon') effect.wallPercent = 0;
      const classic = ['feedback', 'weapon', 'vibration'].includes(effect.mode) && effect.frequencyHz === undefined;
      await service[classic ? 'applyAdaptiveTriggerEffect' : 'applyAdaptiveTriggerEffectV2']({ ...effect, target });
    } else {
      await service[kind](...args);
    }
  };
  try {
    const results = [];
    for (const step of steps) {
      now += step.advance;
      const { status, audio, ...rest } = step.world;
      Object.assign(device.world, rest);
      Object.assign(device.world.status, status);
      Object.assign(device.world.audio, audio);
      hid.list = step.hid;
      output = step.output;
      [device.sent, toasts, muted, outputs, spawned.length] = [[], [], [], [], 0];
      let error = null;
      try {
        await act(step.action);
      } catch (failure) {
        error = failure.message;
      }
      await settle();
      service.emitSnapshot();
      const snapshot = service.getSnapshot();
      // The port shows the new value in both at once.
      delete snapshot.settings.idleDisconnectTimeoutMinutes;
      delete snapshot.status?.idleDisconnectTimeoutMinutes;
      if (step.action[0] !== 'poll') delete snapshot.diagnostics.audioStatus;
      snapshot.batteryMinutesLeft ??= null;
      results.push({
        sent: device.sent.map((report) => Buffer.from(report.slice(7)).toString('hex').replace(/(00)+$/, '')), toasts, muted, outputs, pressed: [...spawned], wish, error, snapshot
      });
    }
    return results;
  } finally {
    Date.now = real.now;
    globalThis.setTimeout = real.setTimeout;
    MockCompanionTransport.open = real.open;
  }
}
