import { ChangeDetectionStrategy, Component, inject } from '@angular/core';
import type { ModelProviderKind } from '../../../core/ipc/gen/ModelProviderKind';
import type { ModelRecommendation } from '../../../core/ipc/gen/ModelRecommendation';
import { SettingsStore } from '../../../core/state/settings.store';

@Component({
  selector: 'app-models-settings',
  templateUrl: './models-settings.html',
  styleUrl: '../settings-shared.scss',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class ModelsSettings {
  protected readonly store = inject(SettingsStore);

  protected onNamingProviderChange(provider: ModelProviderKind): void {
    const cur = this.store.settings().namingLane;
    const defaultUrl =
      provider === 'ollama' ? 'http://localhost:11434' : 'http://localhost:1234/v1';
    const defaultModel = provider === 'ollama' ? 'qwen3.5:0.8b' : '';
    const baseUrl =
      cur.baseUrl &&
      cur.baseUrl !== 'http://localhost:11434' &&
      cur.baseUrl !== 'http://localhost:1234/v1'
        ? cur.baseUrl
        : defaultUrl;
    const model = cur.model ? cur.model : defaultModel;
    this.store.patch({
      namingLane: { ...cur, provider, baseUrl, model },
      ollamaNamingModel: model,
    });
    void this.store.probeNaming();
  }

  protected onNamingHostInput(baseUrl: string): void {
    const cur = this.store.settings().namingLane;
    this.store.patch({ namingLane: { ...cur, baseUrl } });
  }

  protected onNamingModelInput(model: string): void {
    const cur = this.store.settings().namingLane;
    this.store.patch({
      namingLane: { ...cur, model },
      ollamaNamingModel: model,
    });
  }

  protected onNamingApiKeyInput(apiKey: string): void {
    const cur = this.store.settings().namingLane;
    this.store.patch({
      namingLane: { ...cur, apiKey: apiKey.trim() ? apiKey : null },
    });
  }

  protected onHandoffProviderChange(provider: ModelProviderKind): void {
    const cur = this.store.settings().handoffLane;
    const defaultUrl =
      provider === 'ollama' ? 'http://localhost:11434' : 'http://localhost:1234/v1';
    const defaultModel = provider === 'ollama' ? 'gemma4:12b' : '';
    const baseUrl =
      cur.baseUrl &&
      cur.baseUrl !== 'http://localhost:11434' &&
      cur.baseUrl !== 'http://localhost:1234/v1'
        ? cur.baseUrl
        : defaultUrl;
    const model = cur.model ? cur.model : defaultModel;
    this.store.patch({
      handoffLane: { ...cur, provider, baseUrl, model },
      ollamaModel: model,
    });
    void this.store.probeHandoff();
  }

  protected onHandoffHostInput(baseUrl: string): void {
    const cur = this.store.settings().handoffLane;
    this.store.patch({ handoffLane: { ...cur, baseUrl } });
  }

  protected onHandoffModelInput(model: string): void {
    const cur = this.store.settings().handoffLane;
    this.store.patch({
      handoffLane: { ...cur, model },
      ollamaModel: model,
    });
  }

  protected onHandoffApiKeyInput(apiKey: string): void {
    const cur = this.store.settings().handoffLane;
    this.store.patch({
      handoffLane: { ...cur, apiKey: apiKey.trim() ? apiKey : null },
    });
  }

  protected selectNaming(model: string): void {
    const cur = this.store.settings().namingLane;
    this.store.patch({
      ollamaNamingModel: model,
      namingLane: { ...cur, model },
    });
    void this.store.probeNaming();
  }

  protected probeNaming(): void {
    void this.store.probeNaming();
  }

  protected probeHandoff(): void {
    void this.store.probeHandoff();
  }

  protected pull(choice: ModelRecommendation): void {
    void this.store.pullModel(choice);
  }

  protected refreshOllama(): void {
    void this.store.refreshOllama();
  }

  protected save(): void {
    void this.store.save();
  }

  protected formatBytes(value: number | bigint): string {
    const bytes = Number(value);
    if (!bytes) return 'Unknown size';
    const gib = bytes / 1024 ** 3;
    return gib >= 1 ? `${gib.toFixed(1)} GB` : `${Math.round(bytes / 1024 ** 2)} MB`;
  }
}
