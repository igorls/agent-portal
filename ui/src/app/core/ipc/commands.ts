import { Injectable, inject } from '@angular/core';
import { TauriService } from './tauri.service';
import type { AgentDescriptor } from './gen/AgentDescriptor';
import type { AppSettings } from './gen/AppSettings';
import type { BoardSnapshot } from './gen/BoardSnapshot';
import type { CanonicalSession } from './gen/CanonicalSession';
import type { CommandSpec } from './gen/CommandSpec';
import type { DryRunReport } from './gen/DryRunReport';
import type { Health } from './gen/Health';
import type { LedgerEntry } from './gen/LedgerEntry';
import type { MigrationResult } from './gen/MigrationResult';
import type { ModelLaneConfig } from './gen/ModelLaneConfig';
import type { ModelLaneProbe } from './gen/ModelLaneProbe';
import type { NamingReport } from './gen/NamingReport';
import type { OllamaStatus } from './gen/OllamaStatus';
import type { UndoReport } from './gen/UndoReport';
import type { MigrationDestination } from './gen/MigrationDestination';
import type { DestinationChoices } from './gen/DestinationChoices';
import type { SessionSummary } from './gen/SessionSummary';
import type { ChatGptExportChoice } from './gen/ChatGptExportChoice';

export type MigrationMode = 'native' | 'compacted_native' | 'brief';

/**
 * Typed wrappers for every Tauri command. Command names here must stay in
 * sync with src-tauri/src/commands.rs (CI compares the two lists).
 */
@Injectable({ providedIn: 'root' })
export class PortalCommands {
  private readonly tauri = inject(TauriService);

  health(): Promise<Health> {
    return this.tauri.invoke<Health>('health');
  }

  detectAgents(): Promise<AgentDescriptor[]> {
    return this.tauri.invoke<AgentDescriptor[]>('detect_agents');
  }

  getCachedBoard(): Promise<BoardSnapshot | null> {
    return this.tauri.invoke<BoardSnapshot | null>('get_cached_board');
  }

  refreshBoard(): Promise<BoardSnapshot> {
    return this.tauri.invoke<BoardSnapshot>('refresh_board');
  }

  getSessionPreview(
    agentId: string,
    nativeId: string,
    storePath?: string,
  ): Promise<CanonicalSession> {
    return this.tauri.invoke<CanonicalSession>('get_session_preview', {
      agentId,
      nativeId,
      storePath: storePath ?? null,
    });
  }

  checkOllama(): Promise<OllamaStatus> {
    return this.tauri.invoke<OllamaStatus>('check_ollama');
  }

  pullOllamaModel(model: string): Promise<OllamaStatus> {
    return this.tauri.invoke<OllamaStatus>('pull_ollama_model', { model });
  }

  probeModelLane(lane: ModelLaneConfig): Promise<ModelLaneProbe> {
    return this.tauri.invoke<ModelLaneProbe>('probe_model_lane', { lane });
  }

  getSettings(): Promise<AppSettings> {
    return this.tauri.invoke<AppSettings>('get_settings');
  }

  saveSettings(settings: AppSettings): Promise<AppSettings> {
    return this.tauri.invoke<AppSettings>('save_settings', { settings });
  }

  planMigration(
    sourceAgent: string,
    sourceNativeId: string,
    targetAgent: string,
    mode: MigrationMode,
    opts: { enhance?: boolean; sourceStorePath?: string; destination?: MigrationDestination } = {},
  ): Promise<DryRunReport> {
    return this.tauri.invoke<DryRunReport>('plan_migration', {
      sourceAgent,
      sourceNativeId,
      sourceStorePath: opts.sourceStorePath ?? null,
      targetAgent,
      mode,
      enhance: opts.enhance ?? false,
      destination: opts.destination ?? null,
    });
  }

  executeMigration(planId: string): Promise<MigrationResult> {
    return this.tauri.invoke<MigrationResult>('execute_migration', { planId });
  }

  recoverableMigrations(): Promise<DryRunReport[]> {
    return this.tauri.invoke<DryRunReport[]>('recoverable_migrations');
  }

  stageChatgptExport(json: string, conversationId: string | null = null): Promise<SessionSummary> {
    return this.tauri.invoke<SessionSummary>('stage_chatgpt_export', { json, conversationId });
  }

  inspectChatgptExport(json: string): Promise<ChatGptExportChoice[]> {
    return this.tauri.invoke<ChatGptExportChoice[]>('inspect_chatgpt_export', { json });
  }

  migrationDestinations(agentId: string): Promise<DestinationChoices> {
    return this.tauri.invoke<DestinationChoices>('migration_destinations', { agentId });
  }

  launchSession(agentId: string, nativeId: string, cwd: string): Promise<void> {
    return this.tauri.invoke<void>('launch_session', { agentId, nativeId, cwd });
  }

  /** Open an installed agent interactively in a project folder. */
  launchAgentOnProject(agentId: string, cwd: string): Promise<void> {
    return this.tauri.invoke<void>('launch_agent_on_project', { agentId, cwd });
  }

  launchCommand(spec: CommandSpec): Promise<void> {
    return this.tauri.invoke<void>('launch_command', { spec });
  }

  listActivity(): Promise<LedgerEntry[]> {
    return this.tauri.invoke<LedgerEntry[]>('list_activity');
  }

  undoMigration(migrationId: string, force = false): Promise<UndoReport> {
    return this.tauri.invoke<UndoReport>('undo_migration', { migrationId, force });
  }

  namingStatus(): Promise<NamingReport> {
    return this.tauri.invoke<NamingReport>('naming_status');
  }

  searchSessions(query: {
    q: string;
    limit?: number;
    agentIds?: string[];
    project?: string | null;
    projectId?: string | null;
    includeContent?: boolean;
    includeSemantic?: boolean;
  }): Promise<import('./gen/SearchResponse').SearchResponse> {
    return this.tauri.invoke<import('./gen/SearchResponse').SearchResponse>('search_sessions', {
      query: {
        q: query.q,
        limit: query.limit ?? 30,
        agentIds: query.agentIds ?? [],
        project: query.project ?? null,
        projectId: query.projectId ?? null,
        includeContent: query.includeContent ?? true,
        includeSemantic: query.includeSemantic ?? false,
      },
    });
  }

  searchIndexStatus(): Promise<import('./gen/SearchIndexStatus').SearchIndexStatus> {
    return this.tauri.invoke<import('./gen/SearchIndexStatus').SearchIndexStatus>(
      'search_index_status',
    );
  }

  ensureWormdbSidecar(): Promise<number> {
    return this.tauri.invoke<number>('ensure_wormdb_sidecar');
  }

  mcpHttpStatus(): Promise<{
    enabled: boolean;
    running: boolean;
    port: number | null;
    url: string | null;
    tokenRequired: boolean;
  }> {
    return this.tauri.invoke<{
      enabled: boolean;
      running: boolean;
      port: number | null;
      url: string | null;
      tokenRequired: boolean;
    }>('mcp_http_status');
  }

  resetSemanticIndex(): Promise<string> {
    return this.tauri.invoke<string>('reset_semantic_index');
  }

  setSemanticIndexingPaused(paused: boolean): Promise<boolean> {
    return this.tauri.invoke<boolean>('set_semantic_indexing_paused', { paused });
  }
}
