import { create } from "zustand";
import {
  commands,
  events,
  type AppSettingsDto,
  type McpServerDto,
  type McpServerTestResultDto,
  type ModelDownloadProgressEvent,
  type ModelStatusDto,
  type SaveAppSettingsInput,
  type SetMcpToolPolicyInput,
  type UpsertMcpServerInput,
  type UpsertWebhookInput,
  type WebhookEndpointDto,
} from "../bindings";
import { formatAppError } from "./errorFormat";

export type ModelCatalogTab = "mit" | "non_commercial";

export interface SettingsStoreState {
  settings: AppSettingsDto | null;
  models: ModelStatusDto[];
  webhooks: WebhookEndpointDto[];
  mcpServers: McpServerDto[];
  mcpTestResults: Record<string, McpServerTestResultDto>;
  testingMcpServerId: string | null;
  downloadProgress: Record<string, ModelDownloadProgressEvent>;
  activeModelTab: ModelCatalogTab;
  downloadingModelId: string | null;
  verifyingModelId: string | null;
  deletingModelId: string | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
  clearError: () => void;
  setActiveModelTab: (tab: ModelCatalogTab) => void;
  hydrateFromBootstrap: (
    settings: AppSettingsDto,
    models: ModelStatusDto[],
    webhooks: WebhookEndpointDto[],
    mcpServers?: McpServerDto[],
  ) => void;
  refreshSettings: () => Promise<AppSettingsDto | null>;
  refreshModels: () => Promise<ModelStatusDto[]>;
  saveSettings: (input: SaveAppSettingsInput) => Promise<AppSettingsDto | null>;
  acceptNonCommercialLicense: (accepted: boolean) => Promise<AppSettingsDto | null>;
  downloadModel: (modelId: string) => Promise<ModelStatusDto | null>;
  verifyModel: (modelId: string) => Promise<ModelStatusDto | null>;
  deleteModel: (modelId: string) => Promise<ModelStatusDto | null>;
  cancelModelDownload: (modelId: string) => Promise<boolean>;
  upsertWebhook: (input: UpsertWebhookInput) => Promise<WebhookEndpointDto[] | null>;
  deleteWebhook: (endpointId: string) => Promise<WebhookEndpointDto[] | null>;
  refreshMcpServers: () => Promise<McpServerDto[]>;
  upsertMcpServer: (input: UpsertMcpServerInput) => Promise<McpServerDto[] | null>;
  deleteMcpServer: (serverId: string) => Promise<McpServerDto[] | null>;
  testMcpServer: (serverId: string) => Promise<McpServerTestResultDto | null>;
  setMcpToolPolicy: (input: SetMcpToolPolicyInput) => Promise<McpServerDto | null>;
  setDownloadProgress: (progress: ModelDownloadProgressEvent) => void;
  bindEventListeners: () => Promise<() => void>;
}

export const useSettingsStore = create<SettingsStoreState>((set, get) => ({
  settings: null,
  models: [],
  webhooks: [],
  mcpServers: [],
  mcpTestResults: {},
  testingMcpServerId: null,
  downloadProgress: {},
  activeModelTab: "mit",
  downloadingModelId: null,
  verifyingModelId: null,
  deletingModelId: null,
  loading: false,
  saving: false,
  error: null,

  clearError: () => set({ error: null }),

  setActiveModelTab: (tab) => set({ activeModelTab: tab }),

  hydrateFromBootstrap: (settings, models, webhooks, mcpServers = []) =>
    set({
      settings,
      models,
      webhooks,
      mcpServers,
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
    const previousModelsDir = get().settings?.models_dir;
    set({ saving: true, error: null });
    try {
      // Write-only secrets pass straight to Rust KeyringSecretStore; only sanitized flags return.
      const saved = await commands.saveSettings(input);
      let models = get().models;
      let refreshError: string | null = null;
      let downloadProgress = get().downloadProgress;
      if (previousModelsDir !== saved.models_dir) {
        downloadProgress = {};
        try {
          models = await commands.listModels();
        } catch (refreshErr) {
          refreshError = formatAppError(refreshErr);
        }
      }
      set({ settings: saved, models, downloadProgress, saving: false, error: refreshError });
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
    set((state) => {
      const nextProgress = { ...state.downloadProgress };
      delete nextProgress[modelId];
      return {
        downloadingModelId: modelId,
        downloadProgress: nextProgress,
        error: null,
      };
    });
    try {
      const updated = await commands.downloadModel(modelId);
      set((state) => ({
        downloadingModelId: state.downloadingModelId === modelId ? null : state.downloadingModelId,
        models: state.models.map((item) => (item.id === updated.id ? updated : item)),
      }));
      return updated;
    } catch (err) {
      set((state) => ({
        downloadingModelId: state.downloadingModelId === modelId ? null : state.downloadingModelId,
        error: formatAppError(err),
      }));
      return null;
    }
  },

  verifyModel: async (modelId) => {
    set({ verifyingModelId: modelId, error: null });
    try {
      const updated = await commands.verifyModel(modelId);
      set((state) => ({
        verifyingModelId: null,
        models: state.models.map((item) => (item.id === updated.id ? updated : item)),
      }));
      return updated;
    } catch (err) {
      set({ verifyingModelId: null, error: formatAppError(err) });
      return null;
    }
  },

  deleteModel: async (modelId) => {
    set({ deletingModelId: modelId, error: null });
    try {
      const updated = await commands.deleteModel(modelId);
      set((state) => {
        const nextProgress = { ...state.downloadProgress };
        delete nextProgress[modelId];
        return {
          deletingModelId: null,
          downloadProgress: nextProgress,
          models: state.models.map((item) => (item.id === updated.id ? updated : item)),
        };
      });
      return updated;
    } catch (err) {
      set({ deletingModelId: null, error: formatAppError(err) });
      return null;
    }
  },

  cancelModelDownload: async (modelId) => {
    set({ error: null });
    try {
      const cancelled = await commands.cancelModelDownload(modelId);
      return Boolean(cancelled);
    } catch (err) {
      set({ error: formatAppError(err) });
      return false;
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

  refreshMcpServers: async () => {
    set({ loading: true, error: null });
    try {
      const mcpServers = await commands.listMcpServers();
      set({ mcpServers, loading: false });
      return mcpServers;
    } catch (err) {
      set({ loading: false, error: formatAppError(err) });
      return get().mcpServers;
    }
  },

  upsertMcpServer: async (input) => {
    set({ saving: true, error: null });
    try {
      // Write-only Bearer token passes straight to Rust SecretStore; only has_auth_token returns.
      const mcpServers = await commands.upsertMcpServer(input);
      set({ mcpServers, saving: false });
      return mcpServers;
    } catch (err) {
      set({ saving: false, error: formatAppError(err) });
      return null;
    }
  },

  deleteMcpServer: async (serverId) => {
    set({ saving: true, error: null });
    try {
      const mcpServers = await commands.deleteMcpServer(serverId);
      set((state) => {
        const nextResults = { ...state.mcpTestResults };
        delete nextResults[serverId];
        return { mcpServers, mcpTestResults: nextResults, saving: false };
      });
      return mcpServers;
    } catch (err) {
      set({ saving: false, error: formatAppError(err) });
      return null;
    }
  },

  testMcpServer: async (serverId) => {
    set({ testingMcpServerId: serverId, error: null });
    try {
      const result = await commands.testMcpServer(serverId);
      const mcpServers = await commands.listMcpServers();
      set((state) => ({
        testingMcpServerId: null,
        mcpServers,
        mcpTestResults: {
          ...state.mcpTestResults,
          [serverId]: result,
        },
      }));
      return result;
    } catch (err) {
      set({ testingMcpServerId: null, error: formatAppError(err) });
      return null;
    }
  },

  setMcpToolPolicy: async (input) => {
    set({ saving: true, error: null });
    try {
      const updated = await commands.setMcpToolPolicy(input);
      set((state) => ({
        saving: false,
        mcpServers: state.mcpServers.map((srv) => (srv.id === updated.id ? updated : srv)),
      }));
      return updated;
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
