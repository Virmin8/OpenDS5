// SPDX-License-Identifier: AGPL-3.0-only
// The interface's window to the Rust backend.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type {
  AdaptiveTriggerPreviewEffect,
  AudioReactiveHapticsConfig,
  BridgePresetId,
  ChordAssignment,
  ChordFunction,
  HostPersonaMode,
  MuteButtonMode,
  MuteKeyboardBehavior,
  PollingRateMode,
  RemapButtonId,
  TriggerTestMode,
  TriggerTestTarget
} from './shared/protocol';
import type {
  AudioHapticsSession,
  BridgeDiagnostics,
  BridgeSnapshot,
  PicoFirmwareActionResult,
  UiThemePreset,
  WindowsDeviceCleanupResult
} from './shared/types';
import type { EngineStatus, TriggerProfile, TriggerSlotConfig } from './shared/trigger-profiles';
import type {
  GameArtworkEntry,
  GameArtworkSearchResult,
  GameProcessCandidate,
  GameSettingsStatus,
  ImportResult,
  InstalledGamesList,
  LibraryCatalog,
  LibraryEntry,
  PairingResult,
  PairingStage,
  SetupProgressEvent,
  UpdateState
} from './backend-types';
import type { VdsAudioStats, VdsBluetoothMode, VdsDaemonLog, VdsStatus, VdsTraceScope } from './shared/vds';

declare global {
  /** Set by the backend before the page loads. */
  const OPENDS5: { platform: 'linux' | 'win32'; vdsd: boolean; systemPackage: boolean };
}

/** Asks the backend; every channel is answered by app/src-tauri/src/ipc.rs. */
async function call<T>(channel: string, ...args: unknown[]): Promise<T> {
  try {
    return await invoke<T>('call', { channel, args });
  } catch (error) {
    // The backend's errors are plain texts.
    throw error instanceof Error ? error : new Error(String(error));
  }
}

/** Returns what stops listening. */
function on<T>(event: string, callback: (payload: T) => void): () => void {
  let stopped = false;
  const listening = listen<T>(event, ({ payload }) => {
    if (!stopped) callback(payload);
  });
  return () => {
    stopped = true;
    void listening.then((stop) => stop());
  };
}

const api = {
  getStatus: (): Promise<BridgeSnapshot> => call('bridge:getStatus'),
  listDevices: () => call('bridge:listDevices'),
  listAudioHapticsSessions: (): Promise<AudioHapticsSession[]> => (
    call('bridge:listAudioHapticsSessions')
  ),
  applyPreset: (value: BridgePresetId): Promise<BridgeSnapshot> => call('bridge:applyPreset', value),
  selectControllerProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:selectControllerProfile', profileId)
  ),
  saveControllerProfile: (name?: string): Promise<BridgeSnapshot> => (
    call('bridge:saveControllerProfile', name)
  ),
  updateControllerProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:updateControllerProfile', profileId)
  ),
  renameControllerProfile: (profileId: string, name: string): Promise<BridgeSnapshot> => (
    call('bridge:renameControllerProfile', profileId, name)
  ),
  deleteControllerProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:deleteControllerProfile', profileId)
  ),
  setHapticsGain: (value: number): Promise<BridgeSnapshot> => call('bridge:setHapticsGain', value),
  setHapticsEnabled: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setHapticsEnabled', value),
  setFeedbackBoostEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setFeedbackBoostEnabled', value)
  ),
  setHapticsBufferAuto: (enabled: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setHapticsBufferAuto', enabled)
  ),
  setHapticsBufferLength: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setHapticsBufferLength', value)
  ),
  setClassicRumbleGain: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setClassicRumbleGain', value)
  ),
  setClassicRumbleEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setClassicRumbleEnabled', value)
  ),
  setClassicRumbleV1Enabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setClassicRumbleV1Enabled', value)
  ),
  setTriggerEffectIntensity: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setTriggerEffectIntensity', value)
  ),
  setTriggerTestMode: (value: TriggerTestMode): Promise<BridgeSnapshot> => (
    call('bridge:setTriggerTestMode', value)
  ),
  setAdaptiveTriggersEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setAdaptiveTriggersEnabled', value)
  ),
  setSpeakerVolume: (value: number): Promise<BridgeSnapshot> => call('bridge:setSpeakerVolume', value),
  setSpeakerGainLevel: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setSpeakerGainLevel', value)
  ),
  setSpeakerEnabled: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setSpeakerEnabled', value),
  setMicVolume: (value: number): Promise<BridgeSnapshot> => call('bridge:setMicVolume', value),
  setMicMute: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setMicMute', value),
  setAudioReactiveHapticsConfig: (value: Partial<AudioReactiveHapticsConfig>): Promise<BridgeSnapshot> => (
    call('bridge:setAudioReactiveHapticsConfig', value)
  ),
  setDuplexMicEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setDuplexMicEnabled', value)
  ),
  setLightbarColor: (color: string, brightness: number): Promise<BridgeSnapshot> => (
    call('bridge:setLightbarColor', color, brightness)
  ),
  setLightbarEnabled: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setLightbarEnabled', value),
  setLightbarOverrideEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setLightbarOverrideEnabled', value)
  ),
  setMuteButtonAction: (
    mode: MuteButtonMode,
    usage: number,
    modifiers: number,
    behavior: MuteKeyboardBehavior,
    chordStarterEnabled?: boolean
  ): Promise<BridgeSnapshot> => (
    call('bridge:setMuteButtonAction', mode, usage, modifiers, behavior, chordStarterEnabled)
  ),
  setLedEnabled: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setLedEnabled', value),
  setPlayerLedEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setPlayerLedEnabled', value)
  ),
  setIdleDisconnectEnabled: (value: boolean): Promise<BridgeSnapshot> => call('bridge:setIdleDisconnectEnabled', value),
  setIdleDisconnectTimeoutMinutes: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setIdleDisconnectTimeoutMinutes', value)
  ),
  setUsbSuspendDisconnectEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setUsbSuspendDisconnectEnabled', value)
  ),
  setSleepKeybindEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setSleepKeybindEnabled', value)
  ),
  setSpeakerVolumeShortcutEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setSpeakerVolumeShortcutEnabled', value)
  ),
  setControllerPowerSavingEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setControllerPowerSavingEnabled', value)
  ),
  setStartupControllerProfileId: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:setStartupControllerProfileId', profileId)
  ),
  setProfileShortcutEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setProfileShortcutEnabled', value)
  ),
  setMicProcessing: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setMicProcessing', value)
  ),
  setMicSpeakerGainLevel: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setMicSpeakerGainLevel', value)
  ),
  setSpeakerBoostDb: (value: number): Promise<BridgeSnapshot> => (
    call('bridge:setSpeakerBoostDb', value)
  ),
  setMuteLedEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setMuteLedEnabled', value)
  ),
  setStartMinimizedEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setStartMinimizedEnabled', value)
  ),
  setLaunchAtStartupEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setLaunchAtStartupEnabled', value)
  ),
  setShowBatteryPercentTrayIcon: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setShowBatteryPercentTrayIcon', value)
  ),
  setAutoUpdateCheckEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setAutoUpdateCheckEnabled', value)
  ),
  setUiScalePercent: (value: number): Promise<BridgeSnapshot> => call('bridge:setUiScalePercent', value),
  setUiThemePreset: (value: UiThemePreset): Promise<BridgeSnapshot> => (
    call('bridge:setUiThemePreset', value)
  ),
  setPollingRateMode: (value: PollingRateMode): Promise<BridgeSnapshot> => (
    call('bridge:setPollingRateMode', value)
  ),
  setHostPersonaMode: (value: HostPersonaMode): Promise<BridgeSnapshot> => (
    call('bridge:setHostPersonaMode', value)
  ),
  sleepController: (): Promise<BridgeSnapshot> => call('bridge:sleepController'),
  mountPicoBootloader: (): Promise<PicoFirmwareActionResult> => (
    call('bridge:mountPicoBootloader')
  ),
  flashPicoFirmware: (): Promise<PicoFirmwareActionResult> => (
    call('bridge:flashPicoFirmware')
  ),
  nukePicoFlash: (): Promise<PicoFirmwareActionResult> => (
    call('bridge:nukePicoFlash')
  ),
  setNotifyControllerConnection: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setNotifyControllerConnection', value)
  ),
  setNotifyLowBattery: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setNotifyLowBattery', value)
  ),
  setNotifyChargeComplete: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setNotifyChargeComplete', value)
  ),
  setNotifyWeakSignal: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setNotifyWeakSignal', value)
  ),
  setSteamInputNoticeDismissed: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setSteamInputNoticeDismissed', value)
  ),
  setLightbarBatteryWarningEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setLightbarBatteryWarningEnabled', value)
  ),
  setTouchpadMouseEnabled: (value: boolean): Promise<BridgeSnapshot> => (
    call('bridge:setTouchpadMouseEnabled', value)
  ),
  testNotification: (): Promise<BridgeSnapshot> => call('bridge:testNotification'),
  testHaptics: (): Promise<BridgeSnapshot> => call('bridge:testHaptics'),
  testSpeaker: (): Promise<BridgeSnapshot> => call('bridge:testSpeaker'),
  listenToMic: (durationMs: number): Promise<void> => call('bridge:listenToMic', durationMs),
  stopListeningToMic: (): Promise<void> => call('bridge:stopListeningToMic'),
  testClassicRumble: (): Promise<BridgeSnapshot> => call('bridge:testClassicRumble'),
  testAdaptiveTriggers: (mode?: TriggerTestMode, target?: TriggerTestTarget): Promise<BridgeSnapshot> => (
    call('bridge:testAdaptiveTriggers', mode, target)
  ),
  previewAdaptiveTriggerEffect: (effect: AdaptiveTriggerPreviewEffect): Promise<BridgeSnapshot> => (
    call('bridge:previewAdaptiveTriggerEffect', effect)
  ),
  resetAdaptiveTriggers: (): Promise<BridgeSnapshot> => call('bridge:resetAdaptiveTriggers'),
  restoreDefaults: (): Promise<BridgeSnapshot> => call('bridge:restoreDefaults'),
  setButtonRemap: (buttonId: RemapButtonId, targetId: RemapButtonId): Promise<BridgeSnapshot> => (
    call('bridge:setButtonRemap', buttonId, targetId)
  ),
  selectButtonRemappingProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:selectButtonRemappingProfile', profileId)
  ),
  saveButtonRemappingProfile: (name?: string): Promise<BridgeSnapshot> => (
    call('bridge:saveButtonRemappingProfile', name)
  ),
  updateButtonRemappingProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:updateButtonRemappingProfile', profileId)
  ),
  renameButtonRemappingProfile: (profileId: string, name: string): Promise<BridgeSnapshot> => (
    call('bridge:renameButtonRemappingProfile', profileId, name)
  ),
  deleteButtonRemappingProfile: (profileId: string): Promise<BridgeSnapshot> => (
    call('bridge:deleteButtonRemappingProfile', profileId)
  ),
  restoreButtonRemappingDefaults: (): Promise<BridgeSnapshot> => (
    call('bridge:restoreButtonRemappingDefaults')
  ),
  setChordConfiguration: (functions: ChordFunction[], assignments: ChordAssignment[]): Promise<BridgeSnapshot> => (
    call('bridge:setChordConfiguration', functions, assignments)
  ),
  setChordFunctions: (functions: ChordFunction[]): Promise<BridgeSnapshot> => (
    call('bridge:setChordFunctions', functions)
  ),
  setChordAssignments: (assignments: ChordAssignment[]): Promise<BridgeSnapshot> => (
    call('bridge:setChordAssignments', assignments)
  ),
  repairWindowsDeviceCache: (): Promise<WindowsDeviceCleanupResult> => (
    call('bridge:repairWindowsDeviceCache')
  ),
  getDiagnostics: (): Promise<BridgeDiagnostics> => call('bridge:getDiagnostics'),
  minimizeWindow: (): Promise<void> => call('window:minimize'),
  toggleMaximizeWindow: (): Promise<void> => call('window:toggleMaximize'),
  isWindowMaximized: (): Promise<boolean> => call('window:isMaximized'),
  hideWindow: (): Promise<void> => call('window:hide'),
  openExternal: (url: string): Promise<void> => call('window:openExternal', url),
  onWindowMaximizedChange: (callback: (maximized: boolean) => void) => on('window:maximizedChanged', callback),
  onSnapshot: (callback: (snapshot: BridgeSnapshot) => void) => on('bridge:snapshot', callback),
  listTriggerProfiles: (): Promise<TriggerProfile[]> => call('bridge:listTriggerProfiles'),
  saveTriggerProfile: (profile: TriggerProfile): Promise<TriggerProfile> => (
    call('bridge:saveTriggerProfile', profile)
  ),
  deleteTriggerProfile: (id: string): Promise<boolean> => call('bridge:deleteTriggerProfile', id),
  exportTriggerProfile: (id: string): Promise<{ saved: boolean; path?: string }> => (
    call('bridge:exportTriggerProfile', id)
  ),
  importTriggerProfiles: (): Promise<Array<{ file: string; ok: boolean; error?: string; name?: string }>> => (
    call('bridge:importTriggerProfiles')
  ),
  getProfileLibraryCatalog: (): Promise<LibraryCatalog> => (
    call('bridge:getProfileLibraryCatalog')
  ),
  installLibraryProfile: (entry: LibraryEntry): Promise<ImportResult> => (
    call('bridge:installLibraryProfile', entry)
  ),
  resetLibraryProfile: (id: string): Promise<ImportResult> => (
    call('bridge:resetLibraryProfile', id)
  ),
  setTriggerProfilesEnabled: (enabled: boolean): Promise<EngineStatus> => (
    call('bridge:setTriggerProfilesEnabled', enabled)
  ),
  pinTriggerProfile: (id: string | null): Promise<EngineStatus> => (
    call('bridge:pinTriggerProfile', id)
  ),
  getTriggerProfileEngineStatus: (): Promise<EngineStatus> => (
    call('bridge:getTriggerProfileEngineStatus')
  ),
  selectTriggerProfileState: (name: string): Promise<EngineStatus> => (
    call('bridge:selectTriggerProfileState', name)
  ),
  previewTriggerProfileDraft: (
    triggers: { l2: TriggerSlotConfig | null; r2: TriggerSlotConfig | null } | null
  ): Promise<EngineStatus> => (
    call('bridge:previewTriggerProfileDraft', triggers)
  ),
  listCandidateGameProcesses: (): Promise<GameProcessCandidate[]> => (
    call('bridge:listCandidateGameProcesses')
  ),
  /** Open-file dialog for a game's executable; null when cancelled. */
  pickGameExecutable: (): Promise<{ processName: string; title: string } | null> => (
    call('bridge:pickGameExecutable')
  ),
  deleteGameProfile: (id: string, keepTriggerEffects: boolean): Promise<boolean> => (
    call('bridge:deleteGameProfile', id, keepTriggerEffects)
  ),
  listInstalledGames: (refresh?: boolean): Promise<InstalledGamesList> => (
    call('bridge:listInstalledGames', refresh)
  ),
  applyInstalledGameArtwork: (
    profileId: string,
    sourceId: string
  ): Promise<{ ok: true; entry: GameArtworkEntry } | { ok: false; error: string }> => (
    call('bridge:applyInstalledGameArtwork', profileId, sourceId)
  ),
  onStickSample: (listener: (sample: { lx: number; ly: number; buttons: string[] }) => void): (() => void) => on('bridge:stickSample', listener),
  onTriggerProfileEngineStatus: (listener: (status: EngineStatus) => void): (() => void) => on('bridge:triggerProfileEngineStatus', listener),
  getGameSettingsStatus: (): Promise<GameSettingsStatus> => call('bridge:getGameSettingsStatus'),
  enterGameSettingsScope: (id: string): Promise<GameSettingsStatus> => (
    call('bridge:enterGameSettingsScope', id)
  ),
  exitGameSettingsScope: (): Promise<GameSettingsStatus> => call('bridge:exitGameSettingsScope'),
  setGameProfileLink: (gameId: string, profileId: string | null): Promise<BridgeSnapshot> => (
    call('bridge:setGameProfileLink', gameId, profileId)
  ),
  onGameSettingsStatus: (listener: (status: GameSettingsStatus) => void): (() => void) => on('bridge:gameSettingsStatus', listener),
  setSteamGridDbApiKey: (apiKey: string): Promise<BridgeSnapshot> => (
    call('bridge:setSteamGridDbApiKey', apiKey)
  ),
  getGameArtwork: (): Promise<Record<string, string>> => call('bridge:getGameArtwork'),
  searchGameArtwork: (term: string): Promise<
    { ok: true; results: GameArtworkSearchResult[] } | { ok: false; error: string }
  > => call('bridge:searchGameArtwork', term),
  applyGameArtwork: (id: string, game: { id: number; name: string } | null): Promise<
    { ok: true; entry: GameArtworkEntry } | { ok: false; error: string }
  > => call('bridge:applyGameArtwork', id, game),
  removeGameArtwork: (id: string): Promise<Record<string, string>> => (
    call('bridge:removeGameArtwork', id)
  )
};

window.bridge = api;

const setupApi = {
  platform: OPENDS5.platform,
  getPlan: (): Promise<{ steps: string[] } | { unsupported: string }> =>
    call('setup:get-plan'),
  install: (): Promise<void> => call('setup:install'),
  onProgress: (cb: (e: SetupProgressEvent) => void): (() => void) => on('setup:progress', cb),
  skip: (): Promise<void> => call('setup:skip'),
  finish: (): Promise<void> => call('setup:finish'),
  openLog: (): Promise<void> => call('setup:open-log'),
  copyDiagnostics: (): Promise<void> => call('setup:copy-diagnostics'),
};
window.setup = setupApi;

const updateApi = {
  check: (): Promise<UpdateState> => call('update:check'),
  checkNow: (): Promise<{ state: UpdateState; failed: boolean }> => call('update:check-now'),
  start: (): Promise<void> => call('update:start'),
  rebuild: (): Promise<void> => call('update:rebuild'),
  skip: (version: string): Promise<void> => call('update:skip', version),
  dismiss: (): Promise<void> => call('update:dismiss'),
  restart: (): Promise<void> => call('update:restart'),
  openReleasePage: (): Promise<void> => call('update:open-release-page'),
  onState: (cb: (state: UpdateState) => void): (() => void) => on('update:state', cb),
};
window.update = updateApi;

const appInfoApi = {
  version: (): Promise<string> => call('app:version'),
  settingsPath: (): Promise<string> => call('app:settings-path'),
  backupSettings: (): Promise<'saved' | 'cancelled'> => call('app:backup-settings'),
  copySupportReport: (): Promise<void> => call('app:copy-support-report'),
  restoreSettings: (): Promise<'restarting' | 'cancelled'> => call('app:restore-settings'),
};
window.appInfo = appInfoApi;

const vdsApi = {
  platform: OPENDS5.platform,
  /** The companion talks to vdsd (Linux, or Windows with vdsd installed). */
  vdsd: OPENDS5.vdsd,
  /** Installed by a distribution package, which owns the driver and vdsd. */
  systemPackage: OPENDS5.systemPackage,
  getStatus: (): Promise<VdsStatus> => call('vds:getStatus'),
  getVersion: (): Promise<string | null> => call('vds:getVersion'),
  attach: (address: string): Promise<VdsStatus> => call('vds:attach', address),
  detach: (address: string): Promise<VdsStatus> => call('vds:detach', address),
  setBluetoothMode: (mode: VdsBluetoothMode): Promise<VdsStatus> => call('vds:setBluetoothMode', mode),
  setBluetoothAuto: (enabled: boolean, idleSeconds: number): Promise<VdsStatus> => (
    call('vds:setBluetoothAuto', enabled, idleSeconds)
  ),
  uninstallSystem: (purge: boolean): Promise<number> => call('vds:uninstallSystem', purge),
  onUninstallProgress: (cb: (e: SetupProgressEvent) => void): (() => void) => on('vds:uninstallProgress', cb),
  quitApp: (): Promise<void> => call('vds:quitApp'),
  getDaemonLog: (lines?: number): Promise<VdsDaemonLog> => call('vds:getDaemonLog', lines),
  getAudioStats: (): Promise<VdsAudioStats> => call('vds:getAudioStats'),
  /** Linux: pair a DualSense in pairing mode through BlueZ, then attach it. */
  pairStart: (): Promise<{ result: PairingResult; status: VdsStatus | null }> => call('vds:pairStart'),
  pairCancel: (): Promise<void> => call('vds:pairCancel'),
  /** Detach the controller and remove it from the system's Bluetooth pairings. */
  forget: (address: string): Promise<{ status: VdsStatus; error: string }> => call('vds:forget', address),
  onPairProgress: (cb: (stage: PairingStage) => void): (() => void) => on('vds:pairProgress', cb),
  /** Linux: Steam Input has the virtual DualSense open. */
  steamInputActive: (): Promise<boolean> => call('vds:steamInputActive'),
  /** Linux: PipeWire's usual 256-frame blocks for the controller (fixes crackling). */
  getLargerAudioBlocks: (): Promise<boolean> => call('vds:getLargerAudioBlocks'),
  setLargerAudioBlocks: (enabled: boolean): Promise<boolean> => (
    call('vds:setLargerAudioBlocks', enabled)
  ),
  setDaemonTrace: (scope: VdsTraceScope, enabled: boolean): Promise<VdsDaemonLog> => (
    call('vds:setDaemonTrace', scope, enabled)
  ),
};
window.vds = vdsApi;

export type BridgeApi = typeof api;
export type SetupApi = typeof setupApi;
export type UpdateApi = typeof updateApi;
export type AppInfoApi = typeof appInfoApi;
export type VdsApi = typeof vdsApi;
