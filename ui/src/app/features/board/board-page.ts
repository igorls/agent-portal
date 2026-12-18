import { Component, computed, effect, inject, signal } from '@angular/core';
import { CdkDrag, CdkDragPreview, CdkDropList, CdkDragDrop } from '@angular/cdk/drag-drop';
import { BoardStore } from '../../core/state/board.store';
import { PortalCommands } from '../../core/ipc/commands';
import { SessionPreview } from '../preview/session-preview';
import { MigrationWizard, type MigrationRequest } from '../migration/migration-wizard';
import type { CanonicalSession } from '../../core/ipc/gen/CanonicalSession';
import type { SessionSummary } from '../../core/ipc/gen/SessionSummary';
import type { ChatGptExportChoice } from '../../core/ipc/gen/ChatGptExportChoice';

const LANE_ACCENTS: Record<string, string> = {
  'claude-code': '#e8956a',
  'claude-cowork': '#d97757',
  codex: '#5bbfa2',
  bentokit: '#e3b458',
  opencode: '#b98ae0',
  antigravity: '#48c6d9',
  copilot: '#e88fa8',
  cursor: '#7aa2f7',
  'grok-build': '#f0b429',
  'factory-droid': '#ff6b4a',
  pi: '#6b9fff',
  junie: '#8b7cf6',
};

const COLLAPSED_CARD_LIMIT = 6;
const RAIL_WIDTH_DEFAULT = 276;
const RAIL_WIDTH_MIN = 200;
const RAIL_WIDTH_MAX = 520;
const RAIL_WIDTH_KEY = 'portal.railWidth';

/** One agent's sessions for the selected project (a column in the detail). */
interface AgentTrack {
  agentId: string;
  displayName: string;
  installed: boolean;
  /** installed + launchNew — show the column launch control */
  canLaunch: boolean;
  sessions: SessionSummary[];
}

/** A project, deduplicated across agents by shared identity (normalized cwd).
    The sidebar lists these; selecting one drives the detail. */
interface ProjectEntry {
  id: string;
  label: string;
  path: string | null;
  /** agents that actually have sessions here, in lane order (for the dots) */
  agentIds: string[];
  totalSessions: number;
  lastActivityMs: number;
  liveCount: number;
}

@Component({
  selector: 'app-board-page',
  imports: [SessionPreview, MigrationWizard, CdkDropList, CdkDrag, CdkDragPreview],
  templateUrl: './board-page.html',
  styleUrl: './board-page.scss',
})
export class BoardPage {
  protected readonly exportChoices = signal<ChatGptExportChoice[]>([]);
  protected readonly exportSelection = signal('');
  private pendingExportJson = '';
  protected async confirmExport(): Promise<void> {
    try {
      await this.commands.stageChatgptExport(
        this.pendingExportJson,
        this.exportSelection() || null,
      );
      this.cancelExport();
      await this.store.refresh();
    } catch (e) {
      this.previewError.set(String(e));
    }
  }
  protected cancelExport(): void {
    this.pendingExportJson = '';
    this.exportSelection.set('');
    this.exportChoices.set([]);
  }
  protected async importChatgpt(event: Event): Promise<void> {
    const input = event.target as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    try {
      if (file.size > 128 * 1024 * 1024)
        throw new Error('Use a conversation JSON export smaller than 128 MiB');
      this.pendingExportJson = await file.text();
      const choices = await this.commands.inspectChatgptExport(this.pendingExportJson);
      if (choices.length === 1) {
        this.exportSelection.set(choices[0].id);
        await this.confirmExport();
      } else {
        this.exportChoices.set(choices);
        this.exportSelection.set('');
      }
    } catch (e) {
      this.previewError.set(String(e));
    } finally {
      input.value = '';
    }
  }
  protected readonly store = inject(BoardStore);
  private readonly commands = inject(PortalCommands);

  protected readonly collapsedLimit = COLLAPSED_CARD_LIMIT;

  /** per (agent, project) "show all cards" toggle within a track */
  protected readonly shownFull = signal<ReadonlySet<string>>(new Set());
  /** agents hidden via the filter chips (narrow the detail to a pair, etc.) */
  protected readonly hiddenAgents = signal<ReadonlySet<string>>(new Set());
  /** free-text filter over the project rail */
  protected readonly projectFilter = signal('');
  /** explicitly selected project; null falls back to the most-recent one */
  protected readonly selectedId = signal<string | null>(null);
  /** user-resizable width of the project rail, persisted across sessions */
  protected readonly railWidth = signal(RAIL_WIDTH_DEFAULT);

  protected readonly preview = signal<CanonicalSession | null>(null);
  protected readonly previewLoading = signal<string | null>(null);
  protected readonly previewError = signal<string | null>(null);

  protected readonly dragSource = signal<string | null>(null);
  protected readonly migration = signal<MigrationRequest | null>(null);
  /** agent id currently launching from a column/idle control; null when idle */
  protected readonly launchingAgent = signal<string | null>(null);
  protected readonly launchError = signal<string | null>(null);

  /** project identity -> aggregated data, including per-agent session lists */
  private readonly projectIndex = computed(() => {
    const map = new Map<
      string,
      {
        id: string;
        label: string;
        path: string | null;
        perAgent: Map<string, SessionSummary[]>;
        totalSessions: number;
        lastActivityMs: number;
        liveCount: number;
      }
    >();
    for (const lane of this.store.board()?.lanes ?? []) {
      for (const project of lane.projects) {
        const id = project.cwdNormalized ?? project.key;
        let e = map.get(id);
        if (!e) {
          e = {
            id,
            label: project.label,
            path: project.cwdNormalized ?? null,
            perAgent: new Map(),
            totalSessions: 0,
            lastActivityMs: 0,
            liveCount: 0,
          };
          map.set(id, e);
        }
        if (e.label === 'unknown' && project.label !== 'unknown') e.label = project.label;
        const list = e.perAgent.get(lane.agent.id) ?? [];
        for (const s of project.sessions) {
          list.push(s);
          e.totalSessions++;
          if (s.maybeLive) e.liveCount++;
          if (!e.path && s.cwd) e.path = s.cwd;
          const t = s.updatedAt ? new Date(s.updatedAt).getTime() : 0;
          if (!Number.isNaN(t) && t > e.lastActivityMs) e.lastActivityMs = t;
        }
        e.perAgent.set(lane.agent.id, list);
      }
    }
    return map;
  });

  /** sidebar list: every project, most-recently-active first */
  protected readonly projects = computed<ProjectEntry[]>(() => {
    const lanes = this.store.board()?.lanes ?? [];
    const order = new Map(lanes.map((l, i) => [l.agent.id, i] as const));
    return [...this.projectIndex().values()]
      .map((e) => ({
        id: e.id,
        label: e.label,
        path: e.path,
        agentIds: [...e.perAgent.entries()]
          .filter(([, ss]) => ss.length > 0)
          .map(([a]) => a)
          .sort((a, b) => (order.get(a) ?? 99) - (order.get(b) ?? 99)),
        totalSessions: e.totalSessions,
        lastActivityMs: e.lastActivityMs,
        liveCount: e.liveCount,
      }))
      .sort((a, b) => b.lastActivityMs - a.lastActivityMs);
  });

  protected readonly filteredProjects = computed<ProjectEntry[]>(() => {
    const q = this.projectFilter().trim().toLowerCase();
    if (!q) return this.projects();
    return this.projects().filter(
      (p) => p.label.toLowerCase().includes(q) || (p.path ?? '').toLowerCase().includes(q),
    );
  });

  /** effective selection: explicit, else the most-recent project */
  protected readonly activeId = computed(() => this.selectedId() ?? this.projects()[0]?.id ?? null);

  protected readonly activeEntry = computed<ProjectEntry | null>(
    () => this.projects().find((p) => p.id === this.activeId()) ?? null,
  );

  /**
   * Full detail columns: agents that already have sessions on this project
   * (plus offline agents that still show historical sessions). Chip-hidden
   * agents are excluded. Empty installed agents live in `idleTargets` instead.
   */
  protected readonly activeTracks = computed<AgentTrack[]>(() => {
    const id = this.activeId();
    if (id == null) return [];
    const entry = this.projectIndex().get(id);
    const hidden = this.hiddenAgents();
    return (this.store.board()?.lanes ?? [])
      .filter((l) => !hidden.has(l.agent.id))
      .map((l) => ({
        agentId: l.agent.id,
        displayName: l.agent.displayName,
        installed: !!l.agent.installation,
        canLaunch: !!l.agent.installation && l.agent.capabilities.launchNew,
        sessions: entry?.perAgent.get(l.agent.id) ?? [],
      }))
      .filter((t) => t.sessions.length > 0);
  });

  /**
   * Installed agents with no sessions on the selected project. Rendered as
   * compact drop zones in one shared column; a successful migration promotes
   * them into a full column after refresh.
   */
  protected readonly idleTargets = computed<AgentTrack[]>(() => {
    const id = this.activeId();
    if (id == null) return [];
    const entry = this.projectIndex().get(id);
    const hidden = this.hiddenAgents();
    return (this.store.board()?.lanes ?? [])
      .filter((l) => !hidden.has(l.agent.id))
      .filter((l) => !!l.agent.installation)
      .filter((l) => (entry?.perAgent.get(l.agent.id)?.length ?? 0) === 0)
      .map((l) => ({
        agentId: l.agent.id,
        displayName: l.agent.displayName,
        installed: true,
        canLaunch: l.agent.capabilities.launchNew,
        sessions: [] as SessionSummary[],
      }));
  });

  protected readonly dropListIds = computed(() => [
    ...this.activeTracks().map((t) => this.dropListId(t.agentId)),
    ...this.idleTargets().map((t) => this.dropListId(t.agentId)),
  ]);

  /** True while dragging and at least one idle agent accepts the drop. */
  protected readonly idleHasActiveDrop = computed(() =>
    this.idleTargets().some((t) => this.canDropInto(t.agentId)),
  );

  constructor() {
    const saved = Number(localStorage.getItem(RAIL_WIDTH_KEY));
    if (saved >= RAIL_WIDTH_MIN && saved <= RAIL_WIDTH_MAX) this.railWidth.set(saved);
    void this.store.load();

    // Keep board selection available to global search / MCP-facing UI.
    effect(() => {
      const entry = this.activeEntry();
      if (!entry) {
        this.store.setActiveProject(null);
        return;
      }
      this.store.setActiveProject({
        id: entry.id,
        label: entry.label,
        path: entry.path,
      });
    });

    // Global search palette → select project, unhide agent, open preview.
    effect(() => {
      const projectId = this.store.pendingProjectId();
      if (!projectId) return;
      this.selectedId.set(projectId);
      this.store.clearPendingProject();
    });
    effect(() => {
      const hl = this.store.pendingHighlight();
      if (!hl) return;
      this.hiddenAgents.update((set) => {
        if (!set.has(hl.agentId)) return set;
        const next = new Set(set);
        next.delete(hl.agentId);
        return next;
      });
      // Leave highlight for a short moment so CSS can flash if wired later.
      setTimeout(() => this.store.clearPendingHighlight(), 2500);
    });
    effect(() => {
      const preview = this.store.pendingPreview();
      if (!preview) return;
      // Consume immediately so we don't re-open on every recompute.
      const req = this.store.takePendingPreview();
      if (!req) return;
      void this.openPreviewFromSearch(req.agentId, req.nativeId, req.storePath);
    });
  }

  private async openPreviewFromSearch(
    agentId: string,
    nativeId: string,
    storePath?: string,
  ): Promise<void> {
    // Prefer the board summary if present (has full SessionSummary fields).
    for (const lane of this.store.board()?.lanes ?? []) {
      if (lane.agent.id !== agentId) continue;
      for (const project of lane.projects) {
        const s = project.sessions.find((x) => x.nativeId === nativeId);
        if (s) {
          await this.openPreview(s);
          return;
        }
      }
    }
    // Fallback: synthetic summary for preview IPC.
    await this.openPreview({
      agentId,
      nativeId,
      projectKey: '',
      title: null,
      cwd: null,
      gitBranch: null,
      model: null,
      createdAt: null,
      updatedAt: null,
      messageCount: null,
      messageCountExact: false,
      sizeBytes: 0,
      storePath: storePath ?? '',
      maybeLive: false,
    });
  }

  /** Drag the divider between the rail and stage to resize the rail. */
  protected startRailResize(ev: MouseEvent): void {
    ev.preventDefault();
    const startX = ev.clientX;
    const startW = this.railWidth();
    document.body.style.userSelect = 'none';
    document.body.style.cursor = 'col-resize';
    const onMove = (e: MouseEvent) => {
      const w = Math.min(RAIL_WIDTH_MAX, Math.max(RAIL_WIDTH_MIN, startW + (e.clientX - startX)));
      this.railWidth.set(w);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      document.body.style.userSelect = '';
      document.body.style.cursor = '';
      localStorage.setItem(RAIL_WIDTH_KEY, String(this.railWidth()));
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  }

  protected dropListId(agentId: string): string {
    return `track-${agentId}`;
  }

  protected accent(agentId: string): string {
    return LANE_ACCENTS[agentId] ?? '#569cd6';
  }

  protected selectProject(id: string): void {
    this.selectedId.set(id);
  }

  protected isSelected(id: string): boolean {
    return this.activeId() === id;
  }

  protected onFilterInput(event: Event): void {
    this.projectFilter.set((event.target as HTMLInputElement).value);
  }

  protected isAgentHidden(agentId: string): boolean {
    return this.hiddenAgents().has(agentId);
  }

  protected toggleAgent(agentId: string): void {
    const next = new Set(this.hiddenAgents());
    if (!next.delete(agentId)) next.add(agentId);
    this.hiddenAgents.set(next);
  }

  protected laneSessionCount(agentId: string): number {
    let n = 0;
    for (const e of this.projectIndex().values()) n += e.perAgent.get(agentId)?.length ?? 0;
    return n;
  }

  protected visibleCards(track: AgentTrack): SessionSummary[] {
    if (this.isShownFull(track.agentId)) return track.sessions;
    return track.sessions.slice(0, COLLAPSED_CARD_LIMIT);
  }

  protected isShownFull(agentId: string): boolean {
    return this.shownFull().has(`${agentId}::${this.activeId()}`);
  }

  protected toggleShownFull(agentId: string): void {
    const key = `${agentId}::${this.activeId()}`;
    const next = new Set(this.shownFull());
    if (!next.delete(key)) next.add(key);
    this.shownFull.set(next);
  }

  /** any migration (native or brief) possible from the dragged source into targetAgent? */
  protected canDropInto(targetAgent: string): boolean {
    const source = this.dragSource();
    if (!source || source === targetAgent) return false;
    return (this.store.board()?.feasibility ?? []).some(
      (f) => f.source === source && f.target === targetAgent && (f.native || f.brief),
    );
  }

  private feasibilityFor(source: string, target: string) {
    return (this.store.board()?.feasibility ?? []).find(
      (f) => f.source === source && f.target === target,
    );
  }

  protected onDragStarted(agentId: string): void {
    this.dragSource.set(agentId);
  }

  protected onDragEnded(): void {
    this.dragSource.set(null);
  }

  protected onDropTrack(event: CdkDragDrop<AgentTrack>, track: AgentTrack): void {
    const source = event.item.data as SessionSummary;
    if (!source || source.agentId === track.agentId) return;
    const feasibility = this.feasibilityFor(source.agentId, track.agentId);
    if (!feasibility || (!feasibility.native && !feasibility.brief)) return;
    this.migration.set({
      source,
      targetAgent: track.agentId,
      targetLabel: track.displayName,
      native: feasibility.native,
      brief: feasibility.brief,
    });
  }

  protected onMigrationClosed(performed: boolean): void {
    this.migration.set(null);
    if (performed) void this.store.refresh();
  }

  /** Open an agent interactively in the selected project's folder. */
  protected async openAgent(agentId: string, event?: Event): Promise<void> {
    event?.stopPropagation();
    event?.preventDefault();
    const path = this.activeEntry()?.path;
    if (!path) {
      this.launchError.set('Project folder path is unknown — cannot open an agent here.');
      return;
    }
    this.launchingAgent.set(agentId);
    this.launchError.set(null);
    try {
      await this.commands.launchAgentOnProject(agentId, path);
    } catch (e) {
      this.launchError.set(String(e));
    } finally {
      this.launchingAgent.set(null);
    }
  }

  protected launchTitle(track: AgentTrack): string {
    const path = this.activeEntry()?.path;
    if (!path) return 'Project path unknown — cannot launch here';
    if (this.launchingAgent() === track.agentId) return `Opening ${track.displayName}…`;
    return `Open ${track.displayName} in ${path}`;
  }

  protected async openPreview(summary: SessionSummary): Promise<void> {
    this.previewLoading.set(summary.nativeId);
    this.previewError.set(null);
    try {
      const session = await this.commands.getSessionPreview(
        summary.agentId,
        summary.nativeId,
        summary.storePath,
      );
      this.preview.set(session);
    } catch (e) {
      this.previewError.set(String(e));
    } finally {
      this.previewLoading.set(null);
    }
  }

  protected closePreview(): void {
    this.preview.set(null);
  }

  protected timeAgo(iso: string | null): string {
    if (!iso) return '—';
    const then = new Date(iso).getTime();
    if (Number.isNaN(then)) return '—';
    const seconds = Math.round((Date.now() - then) / 1000);
    if (seconds < 60) return 'just now';
    const minutes = Math.round(seconds / 60);
    if (minutes < 60) return `${minutes}m ago`;
    const hours = Math.round(minutes / 60);
    if (hours < 24) return `${hours}h ago`;
    const days = Math.round(hours / 24);
    if (days < 30) return `${days}d ago`;
    const months = Math.round(days / 30);
    return `${months}mo ago`;
  }
}
