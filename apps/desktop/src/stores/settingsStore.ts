import { create } from "zustand";
import {
  commands,
  events,
  type AppSettingsDto,
  type ModelDownloadProgressEvent,
  type ModelStatusDto,
  type SaveAppSettingsInput,
  type UpsertWebhookInput,
  type WebhookEndpointDto,
} from "../bindings";
import { formatAppError } from "./errorFormat";

export type ModelCatalogTab = "mit" | "non_commercial";

export interface SettingsStoreState {
  settings: AppSettingsDto | null;
  models: ModelStatusDto[];
  webhooks: WebhookEndpointDto[];
  downloadProgress: Record<string, ModelDownloadProgressEvent>;
  activeModelTab: ModelCatalogTab;
  downloadingModelId: string | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
  clearError: () => void;
  setActiveModelTab: (tab: ModelCatalogTab) => void;
  hydrateFromBootstrap: (
    settings: AppSettingsDto,
    models: ModelStatusDto[],
    webhooks: WebhookEndpointDto[],
  ) => void;
  refreshSettings: () => Promise<AppSettingsDto | null>;
  refreshModels: () => Promise<ModelStatusDto[]>;
  saveSettings: (input: SaveAppSettingsInput) => Promise<AppSettingsDto | null>;
  acceptNonCommercialLicense: (accepted: boolean) => Promise<AppSettingsDto | null>;
  downloadModel: (modelId: string) => Promise<ModelStatusDto | null>;
  upsertWebhook: (input: UpsertWebhookInput) => Promise<WebhookEndpointDto[] | null>;
  deleteWebhook: (endpointId: string) => Promise<WebhookEndpointDto[] | null>;
  setDownloadProgress: (progress: ModelDownloadProgressEvent) => void;
  bindEventListeners: () => Promise<() => void>;
}

export const useSettingsStore = create<SettingsStoreState>((set, get) => ({
  settings: null,
  models: [],
  webhooks: [],
  downloadProgress: {},
  activeModelTab: "mit",
  downloadingModelId: null,
  loading: false,
  saving: false,
  error: null,

  clearError: () => set({ error: null }),

  setActiveModelTab: (tab) => set({ activeModelTab: tab }),

  hydrateFromBootstrap: (settings, models, webhooks) =>
    set({
      settings,
      models,
      webhooks,
      error: null,
    }),

  refreshSettings: async () => {
    set({ loading: true, error: null });
    try {
      const settings = await commands.getSettings();
      set({ settings, loading: false });
      return settings;
    } catch (err) {
      set({ loading: false, error: formatAppError(err) });
      return null;
    }
  },

  refreshModels: async () => {
    set({ loading: true, error: null });
    try {
      const models = await commands.listModels();
      set({ models, loading: false });
      return models;
    } catch (err) {
      set({ loading: false, error: formatAppError(err) });
      return [];
    }
  },

  saveSettings: async (input) => {
    set({ saving: true, error: null });
    try {
      // Write-only secrets pass straight to Rust KeyringSecretStore; only sanitized flags return.
      const saved = await commands.saveSettings(input);
      set({ settings: saved, saving: false });
      return saved;
    } catch (err) {
      set({ saving: false, error: formatAppError(err) });
      return null;
    }
  },

  acceptNonCommercialLicense: async (accepted) => {
    const current = get().settings;
    if (!current) {
      return null;
    }
    return get().saveSettings({
      settings: {
        ...current,
        non_commercial_license_accepted: accepted,
      },
      fast_llm_api_key: null,
      strong_llm_api_key: null,
      cloud_stt_api_key: null,
    });
  },

  downloadModel: async (modelId) => {
    set({ downloadingModelId: modelId, error: null });
    try {
      const updated = await commands.downloadModel(modelId);
      set((state) => ({
        downloadingModelId: null,
        models: state.models.map((item) => (item.id === updated.id ? updated : item)),
      }));
      return updated;
    } catch (err) {
      set({ downloadingModelId: null, error: formatAppError(err) });
      return null;
    }
  },

  upsertWebhook: async (input) => {
    set({ saving: true, error: null });
    try {
      // Raw HMAC secrets never persist in frontend state; Rust stores them in KeyringSecretStore.
      const endpoints = await commands.upsertWebhookEndpoint(input);
      set({ webhooks: endpoints, saving: false });
      return endpoints;
    } catch (err) {
      set({ saving: false, error: formatAppError(err) });
      return null;
    }
  },

  deleteWebhook: async (endpointId) => {
    set({ saving: true, error: null });
    try {
      const endpoints = await commands.deleteWebhookEndpoint(endpointId);
      set({ webhooks: endpoints, saving: false });
      return endpoints;
    } catch (err) {
      set({ saving: false, error: formatAppError(err) });
      return null;
    }
  },

  setDownloadProgress: (progress) =>
    set((state) => ({
      downloadProgress: {
        ...state.downloadProgress,
        [progress.model_id]: progress,
      },
    })),

  bindEventListeners: async () => {
    const unlisten = await events.modelDownloadProgressEvent.listen((ev) => {
      useSettingsStore.getState().setDownloadProgress(ev.payload);
    });
    return unlisten;
  },
}));
