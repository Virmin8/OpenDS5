// SPDX-License-Identifier: AGPL-3.0-only
// What the Rust backend sends, for the interface.

import type { TriggerProfile } from './shared/trigger-profiles';

export interface GameProcessCandidate {
  name: string;
  kind: 'proton' | 'game-path' | 'other';
}

export interface LibraryEntry {
  file: string;
  name: string;
  game: string;
  author: string;
  description: string;
  capabilities: string;
  tier: 'verified' | 'community';
  origin?: { kind: 'port'; from: string };
}

export interface NativeGameFeatures {
  triggers: boolean;
  haptics: boolean;
  lightbar: boolean;
}

export interface LibraryCatalog {
  entries: LibraryEntry[];
  /** Games without `features` have at least adaptive triggers. */
  nativeGames: Array<{ game: string; features?: NativeGameFeatures }>;
  fetchedAtMs: number;
  fromCache: boolean;
  error?: string;
}

export type ImportResult =
  | { ok: true; profile: TriggerProfile }
  | { ok: false; error: string };

export type UpdateState =
  | { phase: 'idle' }
  | { phase: 'offer'; version: string; currentVersion: string; notes: string; sizeBytes: number }
  | { phase: 'notify'; version: string; url: string; manager: 'nixos' | 'package' }
  | { phase: 'downloading'; version: string; received: number; total: number }
  | { phase: 'verifying'; version: string }
  | { phase: 'installing'; version: string; step: string; index: number; total: number }
  | { phase: 'restart'; version: string }
  | { phase: 'failed'; version: string; message: string; retry: 'download' | 'rebuild' }
  | { phase: 'readonly'; version: string; url: string };

export interface GameArtworkSearchResult {
  id: number;
  name: string;
}

export interface GameArtworkEntry {
  fileName: string;
  gameId: number;
  gameName: string;
}

export interface GameSettingsStatus {
  /** The game (by trigger profile) whose settings are selected. */
  appliedProfileId: string | null;
  appliedBy: 'editing' | 'game-active' | null;
  editingProfileId: string | null;
}

export interface InstalledGamesList {
  games: Array<{
    source: 'steam' | 'heroic' | 'lutris' | 'epic';
    name: string;
    sourceId: string;
    installDir: string | null;
    /** Best guess first. */
    processCandidates: string[];
    artwork: { kind: 'file'; path: string } | { kind: 'url'; url: string } | null;
    cover: string | null;
    junkCandidates: string[];
  }>;
  errors: string[];
}

export type SetupProgressEvent =
  | { event: 'plan'; total: number; steps: string[]; log: string }
  | { event: 'step'; index: number; status: 'start' | 'ok' | 'fail'; exit?: number }
  | { event: 'done'; exit: number };

export type PairingStage =
  | 'to-normal' | 'starting' | 'searching' | 'pairing' | 'trusting' | 'restoring' | 'attaching';

export type PairingResult =
  | { ok: true; address: string; name: string }
  | { ok: false; cancelled: boolean; error: string };
