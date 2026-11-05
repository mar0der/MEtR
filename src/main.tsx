import React, { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import {
  Activity,
  Cloud,
  Database,
  FolderPlus,
  FolderOpen,
  Pencil,
  RefreshCw,
  Settings,
  ShieldCheck,
  Trash2,
  WalletCards,
  Download,
  AlertCircle
} from "lucide-react";
import "./styles.css";
import { checkForUpdates } from "./updater";

type UsageTotals = {
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  cache_write_tokens: number;
  cache_read_tokens: number;
  reasoning_tokens: number;
  tool_tokens: number;
  unknown_tokens: number;
  total_tokens: number;
};

type ProviderSummary = {
  provider_id: string;
  display_name: string;
  totals: UsageTotals;
  api_equivalent_cost: number;
  subscription_amount: number;
  net_savings_vs_api: number;
  source_count: number;
  last_seen: string | null;
};

type ProjectSummary = {
  id: string;
  provider_id: string;
  display_name: string;
  path: string | null;
  totals: UsageTotals;
  api_equivalent_cost: number;
  first_seen: string | null;
  last_seen: string | null;
};

type SessionSummary = {
  id: string;
  provider_id: string;
  project_name: string | null;
  project_path: string | null;
  model: string | null;
  event_type: string | null;
  timestamp: string;
  input_tokens: number;
  effective_input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
  total_tokens: number;
  input_cost: number | null;
  output_cost: number | null;
  cached_cost: number | null;
  other_cost: number | null;
  api_equivalent_cost: number | null;
  confidence: string;
};

type PaginatedSessions = {
  sessions: SessionSummary[];
  total_count: number;
};

type DashboardSummary = {
  providers: ProviderSummary[];
  totals: UsageTotals;
  subscriptions_total: number;
  api_equivalent_total: number;
  net_savings_vs_api: number;
  break_even_progress: number | null;
  top_projects: ProjectSummary[];
  recent_sessions: SessionSummary[];
};

type Source = {
  id: string;
  provider_id: string;
  parser_id: string;
  display_name: string;
  path: string;
  enabled: boolean;
  detection_confidence: string;
  last_scan_status: string | null;
  last_scan_message: string | null;
};

type DetectedSource = {
  provider_id: string;
  parser_id: string;
  display_name: string;
  path: string;
  confidence: string;
  found_file_count: number;
  notes: string;
};

type Subscription = {
  id: string;
  provider_id: string;
  product_name: string;
  monthly_amount: number;
  currency: string;
  billing_anchor_day: number;
  enabled: boolean;
  start_date: string;
  end_date: string;
  autorenew: boolean;
};

type PriceDraft = {
  input: string;
  output: string;
  cached: string;
  cacheWrite: string;
  cacheRead: string;
};

const emptyPriceDraft = (): PriceDraft => ({
  input: "",
  output: "",
  cached: "",
  cacheWrite: "",
  cacheRead: "",
});

function optionalRate(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) ? parsed : null;
}

type PricingEntry = {
  id: string;
  provider_id: string;
  model: string;
  aliases: string[];
  input_per_1m: number | null;
  output_per_1m: number | null;
  cached_input_per_1m: number | null;
  cache_write_per_1m: number | null;
  cache_read_per_1m: number | null;
  source_url: string | null;
};

type MissingModel = {
  provider_id: string;
  model: string;
  event_count: number;
};

type Project = {
  id: string;
  provider_id: string;
  display_name: string;
  path: string | null;
  custom_name: string | null;
  merged_into_project_id: string | null;
  effective_name: string;
};

type SyncStatus = {
  configured: boolean;
  server_url: string;
  logged_in: boolean;
  username: string | null;
  device_name: string | null;
  last_sync_at: string | null;
  last_sync_attempt_at: string | null;
  pending_events: number;
  sync_error_count: number;
  quarantined_count?: number;
  last_sync_error: string | null;
  sync_enabled: boolean;
  project_root: string | null;
};

type ScanResult = {
  imported: number;
  newest?: Record<string, string>;
};

const AUTO_SYNC_HEARTBEAT_MS = 60 * 60 * 1000;

type SyncResult = {
  uploaded: number;
  batches: number;
  subscriptions_uploaded: number;
  set_aside?: number;
  errors: string[];
};

const setAsideText = (result: SyncResult) =>
  (result.set_aside ?? 0) > 0 ? ` ${result.set_aside} rejected by the server and set aside (see Settings).` : "";

type Tab = "all" | "settings";
type SubscriptionForm = {
  provider_id: string;
  product_name: string;
  monthly_amount: string;
  currency: string;
  billing_anchor_day: string;
  start_date: string;
  end_date: string;
  autorenew: boolean;
};

function providerForTab(tab: Tab | string): string | undefined {
  return tab === "all" || tab === "settings" ? undefined : tab;
}

const demoSummary: DashboardSummary = {
  providers: [],
  totals: emptyTotals(),
  subscriptions_total: 0,
  api_equivalent_total: 0,
  net_savings_vs_api: 0,
  break_even_progress: null,
  top_projects: [],
  recent_sessions: []
};

function App() {
  const [summary, setSummary] = useState<DashboardSummary>(demoSummary);
  const [sources, setSources] = useState<Source[]>([]);
  const [detected, setDetected] = useState<DetectedSource[]>([]);
  const [subscriptions, setSubscriptions] = useState<Subscription[]>([]);
  const [pricing, setPricing] = useState<PricingEntry[]>([]);
  const [missingModels, setMissingModels] = useState<MissingModel[]>([]);
  const [activeTab, setActiveTab] = useState<Tab | string>("all");
  const [status, setStatus] = useState("Ready");
  const [manualPath, setManualPath] = useState("");
  const { start: defaultSubStart, end: defaultSubEnd } = defaultSubscriptionDates();
  const [subForm, setSubForm] = useState<SubscriptionForm>({
    provider_id: "openai",
    product_name: "ChatGPT",
    monthly_amount: "20",
    currency: "USD",
    billing_anchor_day: "13",
    start_date: defaultSubStart,
    end_date: defaultSubEnd,
    autorenew: true
  });
  const [editingSubId, setEditingSubId] = useState<string | null>(null);
  const [syncStatus, setSyncStatus] = useState<SyncStatus | null>(null);
  const [syncForm, setSyncForm] = useState({
    server_url: "https://metr.petarpetkov.com",
    login: "",
    password: ""
  });
  const [syncLoading, setSyncLoading] = useState(false);
  const [scanLoading, setScanLoading] = useState(false);
  const [fullScanLoading, setFullScanLoading] = useState(false);
  const [sourceLoading, setSourceLoading] = useState(false);
  const [detectLoading, setDetectLoading] = useState(false);
  const [refreshLoading, setRefreshLoading] = useState(false);
  const [updateCheckLoading, setUpdateCheckLoading] = useState(false);
  const [clearLoading, setClearLoading] = useState(false);
  const [projectRootLoading, setProjectRootLoading] = useState(false);
  const [pricingLoading, setPricingLoading] = useState(false);
  const [subscriptionLoading, setSubscriptionLoading] = useState(false);
  const [projectRoot, setProjectRoot] = useState<string | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [appVersion, setAppVersion] = useState<string>("");
  const [newPriceForm, setNewPriceForm] = useState<Record<string, PriceDraft>>({});
  const [paginatedSessions, setPaginatedSessions] = useState<PaginatedSessions>({ sessions: [], total_count: 0 });
  const [sessionPage, setSessionPage] = useState(1);
  const SESSIONS_PER_PAGE = 50;

  // Refs to avoid stale closures in setInterval
  const activeTabRef = React.useRef(activeTab);
  const sessionPageRef = React.useRef(sessionPage);
  activeTabRef.current = activeTab;
  sessionPageRef.current = sessionPage;

  // True while a manual or automatic sync runs, so they never overlap.
  const syncBusyRef = React.useRef(false);

  // Ref to guard against out-of-order fetchSessions responses
  const sessionRequestIdRef = React.useRef(0);
  const previousSessionTabRef = React.useRef(activeTab);

  // Refs for debounced project-root saves and race-condition guard
  const projectRootDebounceRef = React.useRef<number | undefined>(undefined);
  const projectRootRequestIdRef = React.useRef(0);

  const fetchSessions = async (page: number, provider?: string) => {
    const requestId = ++sessionRequestIdRef.current;
    const requestedProvider = provider ?? null;
    try {
      const result = await api<PaginatedSessions>("get_recent_sessions", {
        providerId: requestedProvider,
        offset: (page - 1) * SESSIONS_PER_PAGE,
        limit: SESSIONS_PER_PAGE,
      });
      // Ignore stale responses that no longer match the visible tab/page.
      if (
        sessionRequestIdRef.current !== requestId ||
        requestedProvider !== (providerForTab(activeTabRef.current) ?? null) ||
        page !== sessionPageRef.current
      ) {
        return;
      }
      setPaginatedSessions(result);
    } catch (error) {
      setStatus(message(error));
    }
  };

  // Uploads new calls without waiting for a Sync click. Runs only when logged in
  // and there is something to send, or as an hourly heartbeat. Returns a short
  // note for the status line ("" when it did not sync); sync_now also records
  // errors in the Sync panel.
  // Calls the server rejected keep a sync_error and wait for the hourly attempt,
  // so one bad batch is not retried every 5 minutes.
  const autoSync = async (): Promise<string> => {
    if (syncBusyRef.current) return "";
    let started = false;
    try {
      const sync = await api<SyncStatus>("get_sync_status");
      if (!sync.logged_in || !sync.sync_enabled) return "";
      const lastAttempt = sync.last_sync_attempt_at ? new Date(sync.last_sync_attempt_at).getTime() : 0;
      const stale = Number.isNaN(lastAttempt) || Date.now() - lastAttempt > AUTO_SYNC_HEARTBEAT_MS;
      if (sync.pending_events - sync.sync_error_count <= 0 && !stale) return "";
      if (syncBusyRef.current) return "";
      syncBusyRef.current = true;
      started = true;
      setSyncLoading(true);
      const result = await api<SyncResult>("sync_now");
      return result.errors.length > 0
        ? ` Upload failed: ${result.errors[0]}${setAsideText(result)}`
        : ` Uploaded ${result.uploaded} to the server.${setAsideText(result)}`;
    } catch (error) {
      return ` Upload failed: ${message(error)}`;
    } finally {
      if (started) {
        syncBusyRef.current = false;
        setSyncLoading(false);
      }
    }
  };

  const refresh = async (showBusy = true) => {
    if (showBusy) setRefreshLoading(true);
    try {
      const [nextSummary, nextSources, nextSubs, nextPricing, nextMissing, nextSync, nextProjectRoot, nextProjects] = await Promise.all([
        api<DashboardSummary>("get_dashboard_summary"),
        api<Source[]>("list_sources"),
        api<Subscription[]>("list_subscriptions"),
        api<PricingEntry[]>("list_pricing_catalog"),
        api<MissingModel[]>("list_missing_models"),
        api<SyncStatus>("get_sync_status"),
        api<string | null>("get_project_root"),
        api<{ projects: Project[] }>("list_projects").then((r) => r.projects)
      ]);
      setSummary(nextSummary);
      setSources(nextSources);
      setSubscriptions(nextSubs);
      setPricing(nextPricing);
      setMissingModels(nextMissing);
      setSyncStatus(nextSync);
      setProjectRoot(nextProjectRoot);
      setProjects(nextProjects);
      if (nextSync.logged_in && nextSync.server_url) {
        setSyncForm((s) => ({ ...s, server_url: nextSync.server_url }));
      }
      await fetchSessions(sessionPageRef.current, providerForTab(activeTabRef.current));
      setStatus("Data refreshed");
    } catch (error) {
      setStatus(message(error));
    } finally {
      if (showBusy) setRefreshLoading(false);
    }
  };

  useEffect(() => {
    // Defer initial data load so the UI renders first (prevents white screen on slow DB ops)
    const initTimer = window.setTimeout(() => {
      refresh(false).catch((err) => {
        console.error("[MEtR] Initial refresh failed:", err);
        setStatus("Failed to load data. Try restarting the app.");
      });
    }, 100);
    getVersion().then((v) => setAppVersion(v)).catch(() => setAppVersion(""));
    return () => clearTimeout(initTimer);
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    listen("sync-progress", (event) => {
      const payload = event.payload as Record<string, unknown>;
      if (
        typeof payload !== "object" ||
        payload === null ||
        typeof payload.uploaded !== "number" ||
        typeof payload.total !== "number" ||
        Number.isNaN(payload.uploaded) ||
        Number.isNaN(payload.total)
      ) {
        console.warn("[MEtR] Invalid sync-progress payload:", event.payload);
        return;
      }
      setStatus(`Syncing... ${payload.uploaded.toLocaleString()} / ${payload.total.toLocaleString()} events uploaded`);
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  useEffect(() => {
    const updateCheckId = window.setTimeout(() => {
      void checkForUpdates(false);
    }, 5000);

    // Recursive setTimeout loops that wait for the previous invocation to finish
    // and pause while the document is hidden to avoid stacking async work.
    const startRefreshLoop = () => {
      let running = false;
      let timeoutId: number | undefined;
      const tick = async () => {
        if (document.hidden || running) {
          timeoutId = window.setTimeout(tick, 30_000);
          return;
        }
        running = true;
        try {
          await refresh(false);
        } catch {
          // Keep background polling quiet in the UI.
        } finally {
          running = false;
          timeoutId = window.setTimeout(tick, 30_000);
        }
      };
      timeoutId = window.setTimeout(tick, 30_000);
      return () => {
        if (timeoutId) window.clearTimeout(timeoutId);
      };
    };

    // Scanning and uploading in the background run in the app itself (Rust),
    // every 5 minutes, also while this window is hidden or minimized.

    const stopRefresh = startRefreshLoop();

    return () => {
      window.clearTimeout(updateCheckId);
      stopRefresh();
    };
  }, []);

  const providerTabs = useMemo(() => {
    const ids = new Set<string>();
    (summary.providers || []).forEach((p) => ids.add(p.provider_id));
    (sources || []).forEach((s) => ids.add(s.provider_id));
    return Array.from(ids).map((id) => ({
      id,
      label: summary.providers.find((p) => p.provider_id === id)?.display_name ?? id
    }));
  }, [summary.providers, sources]);

  const activeProvider = summary.providers.find((p) => p.provider_id === activeTab);
  const filteredProjects =
    activeTab === "all" || activeTab === "settings"
      ? summary.top_projects
      : summary.top_projects.filter((p) => p.provider_id === activeTab);

  useEffect(() => {
    if (activeTab === "settings") {
      return;
    }

    if (previousSessionTabRef.current !== activeTab) {
      previousSessionTabRef.current = activeTab;
      sessionRequestIdRef.current += 1;
      setPaginatedSessions({ sessions: [], total_count: 0 });
      if (sessionPage !== 1) {
        setSessionPage(1);
        return;
      }
    }

    fetchSessions(sessionPage, providerForTab(activeTab));
  }, [activeTab, sessionPage]);

  const runDetection = async () => {
    if (detectLoading) return;
    setDetectLoading(true);
    try {
      const result = await api<DetectedSource[]>("detect_sources");
      setDetected(result);
      setStatus(result.length ? `Detected ${result.length} source folder(s)` : "No standard source folders found");
    } catch (error) {
      setStatus(message(error));
    } finally {
      setDetectLoading(false);
    }
  };

  const addDetected = async (source: DetectedSource) => {
    await api("add_source", {
      input: {
        path: source.path,
        provider_id: source.provider_id,
        parser_id: source.parser_id,
        display_name: source.display_name
      }
    });
    await refresh(false);
  };

  const addManual = async () => {
    if (!manualPath.trim() || sourceLoading) return;
    setSourceLoading(true);
    try {
      await api("add_source", { input: { path: manualPath.trim() } });
      setManualPath("");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSourceLoading(false);
    }
  };

  const rescanAll = async () => {
    if (scanLoading) return;
    setScanLoading(true);
    setStatus("Scanning new and changed files...");
    try {
      const result = await api<ScanResult>("rescan_all");
      const synced = await autoSync();
      setStatus(`Scan complete. Imported ${result.imported} new model call(s).${newestCallsText(result.newest)}${synced}`);
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setScanLoading(false);
    }
  };

  const fullRescanAll = async () => {
    if (fullScanLoading) return;
    setFullScanLoading(true);
    setStatus("Full rescan running...");
    try {
      const result = await api<ScanResult>("rescan_all_full");
      const synced = await autoSync();
      setStatus(`Full rescan complete. Imported ${result.imported} new model call(s).${newestCallsText(result.newest)}${synced}`);
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setFullScanLoading(false);
    }
  };

  const clearAllData = async () => {
    if (!window.confirm("WARNING: This will permanently delete all model calls, projects, conversations, and scan history. Your source folders and subscriptions will remain. This cannot be undone.")) {
      return;
    }
    setClearLoading(true);
    setStatus("Clearing all data...");
    try {
      await api("clear_parsed_data");
      setStatus("All data cleared. Run Full Rescan to rebuild from source files.");
      setPaginatedSessions({ sessions: [], total_count: 0 });
      setSessionPage(1);
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setClearLoading(false);
    }
  };

  const resetSubForm = () => {
    const { start, end } = defaultSubscriptionDates();
    setSubForm({
      provider_id: "openai",
      product_name: "ChatGPT",
      monthly_amount: "20",
      currency: "USD",
      billing_anchor_day: "13",
      start_date: start,
      end_date: end,
      autorenew: true
    });
    setEditingSubId(null);
  };

  const addSubscription = async () => {
    setSubscriptionLoading(true);
    try {
      await api("create_subscription", {
        input: {
          provider_id: subForm.provider_id,
          product_name: subForm.product_name,
          monthly_amount: Number(subForm.monthly_amount),
          currency: subForm.currency,
          billing_anchor_day: Number(subForm.billing_anchor_day),
          start_date: subForm.start_date,
          end_date: subForm.end_date,
          autorenew: subForm.autorenew
        }
      });
      setStatus("Subscription added");
      resetSubForm();
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSubscriptionLoading(false);
    }
  };

  const startSubscriptionEdit = (sub: Subscription) => {
    setSubForm({
      provider_id: sub.provider_id,
      product_name: sub.product_name,
      monthly_amount: String(sub.monthly_amount),
      currency: sub.currency,
      billing_anchor_day: String(sub.billing_anchor_day),
      start_date: sub.start_date,
      end_date: sub.end_date,
      autorenew: sub.autorenew
    });
    setEditingSubId(sub.id);
  };

  const cancelSubscriptionEdit = () => {
    resetSubForm();
  };

  const saveSubscription = async () => {
    if (!editingSubId) return;
    setSubscriptionLoading(true);
    try {
      await api("update_subscription", {
        id: editingSubId,
        input: {
          provider_id: subForm.provider_id,
          product_name: subForm.product_name,
          monthly_amount: Number(subForm.monthly_amount),
          currency: subForm.currency,
          billing_anchor_day: Number(subForm.billing_anchor_day),
          start_date: subForm.start_date,
          end_date: subForm.end_date,
          autorenew: subForm.autorenew
        }
      });
      setStatus("Subscription updated");
      resetSubForm();
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSubscriptionLoading(false);
    }
  };

  const deleteSubscription = async (id: string) => {
    setSubscriptionLoading(true);
    try {
      await api("delete_subscription", { id });
      setStatus("Subscription deleted");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSubscriptionLoading(false);
    }
  };

  const removeSource = async (source_id: string) => {
    setSourceLoading(true);
    try {
      await api("remove_source", { sourceId: source_id });
      setStatus("Source removed");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSourceLoading(false);
    }
  };

  const doLogin = async () => {
    setSyncLoading(true);
    try {
      const result = await api<SyncStatus>("login_sync", {
        input: {
          login: syncForm.login,
          password: syncForm.password,
          server_url: syncForm.server_url
        }
      });
      setSyncStatus(result);
      setStatus(`Logged in as ${result.username ?? syncForm.login}`);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSyncLoading(false);
    }
  };

  const doLogout = async () => {
    setSyncLoading(true);
    try {
      const result = await api<SyncStatus>("logout_sync");
      setSyncStatus(result);
      setStatus("Logged out");
    } catch (error) {
      setStatus(message(error));
    } finally {
      setSyncLoading(false);
    }
  };

  const doSync = async () => {
    if (syncBusyRef.current) return;
    syncBusyRef.current = true;
    setSyncLoading(true);
    setStatus("Syncing...");
    try {
      const result = await api<SyncResult>("sync_now");
      if (result.errors.length > 0) {
        const firstError = result.errors[0];
        const others = result.errors.length > 1 ? ` (+${result.errors.length - 1} more)` : "";
        setStatus(`Sync failed: ${firstError}${others}${setAsideText(result)}`);
      } else {
        setStatus(`Synced ${result.uploaded} model call(s), ${result.subscriptions_uploaded} subscription(s).${setAsideText(result)}`);
      }
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      syncBusyRef.current = false;
      setSyncLoading(false);
    }
  };

  const doFullResync = async () => {
    if (syncBusyRef.current) return;
    if (!window.confirm("Full resync will re-upload local model calls to repair server-side project, model, and cost fields. Continue?")) {
      return;
    }
    syncBusyRef.current = true;
    setSyncLoading(true);
    setStatus("Running full resync...");
    try {
      const result = await api<SyncResult>("full_resync");
      if (result.errors.length > 0) {
        const firstError = result.errors[0];
        const others = result.errors.length > 1 ? ` (+${result.errors.length - 1} more)` : "";
        setStatus(`Full resync failed: ${firstError}${others}${setAsideText(result)}`);
      } else {
        setStatus(`Full resync sent ${result.uploaded} event(s), ${result.subscriptions_uploaded} subscription(s).${setAsideText(result)}`);
      }
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      syncBusyRef.current = false;
      setSyncLoading(false);
    }
  };

  const doPullPricing = async () => {
    setPricingLoading(true);
    setStatus("Pulling prices from server...");
    try {
      const result = await api<{ pulled: number }>("pull_pricing");
      setStatus(`Pulled ${result.pulled} price(s) from server`);
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setPricingLoading(false);
    }
  };

  const doPushPricing = async () => {
    setPricingLoading(true);
    setStatus("Pushing local prices to server...");
    try {
      const result = await api<{ pushed: number }>("push_pricing");
      setStatus(`Pushed ${result.pushed} price(s) to server`);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setPricingLoading(false);
    }
  };

  const addLocalPricing = async (providerId: string, model: string) => {
    const key = `${providerId}::${model}`;
    const form = newPriceForm[key];
    if (!form || !form.input || !form.output) return;
    setPricingLoading(true);
    setStatus(`Adding price for ${model}...`);
    try {
      await api("add_pricing", {
        input: {
          provider_id: providerId,
          model: model,
          input_per_1m: Number(form.input),
          output_per_1m: Number(form.output),
          cached_input_per_1m: optionalRate(form.cached),
          cache_write_per_1m: optionalRate(form.cacheWrite),
          cache_read_per_1m: optionalRate(form.cacheRead),
        }
      });
      setStatus(`Price added for ${model}`);
      setNewPriceForm((prev) => {
        const next = { ...prev };
        delete next[key];
        return next;
      });
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setPricingLoading(false);
    }
  };

  const persistProjectRoot = async (value: string) => {
    const requestId = ++projectRootRequestIdRef.current;
    setProjectRootLoading(true);
    try {
      const result = await api<SyncStatus>("set_project_root", { projectRoot: value || null });
      // Ignore stale responses from out-of-order saves.
      if (projectRootRequestIdRef.current !== requestId) return;
      setSyncStatus((prev) => (prev ? { ...prev, project_root: result.project_root } : result));
      setStatus("Project root updated");
    } catch (error) {
      if (projectRootRequestIdRef.current !== requestId) return;
      setStatus(message(error));
    } finally {
      if (projectRootRequestIdRef.current === requestId) {
        setProjectRootLoading(false);
      }
    }
  };

  const updateProjectRoot = (value: string) => {
    setProjectRoot(value);
    if (projectRootDebounceRef.current) {
      window.clearTimeout(projectRootDebounceRef.current);
    }
    projectRootDebounceRef.current = window.setTimeout(() => {
      void persistProjectRoot(value);
    }, 500);
  };

  const commitProjectRoot = (value: string) => {
    setProjectRoot(value);
    if (projectRootDebounceRef.current) {
      window.clearTimeout(projectRootDebounceRef.current);
      projectRootDebounceRef.current = undefined;
    }
    void persistProjectRoot(value);
  };

  const doRebuildProjects = async () => {
    setProjectRootLoading(true);
    setStatus("Rebuilding projects...");
    try {
      const result = await api<{ rebuilt: number }>("rebuild_projects");
      setStatus(`Rebuilt ${result.rebuilt} event(s) into projects`);
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    } finally {
      setProjectRootLoading(false);
    }
  };

  const renameProject = async (projectId: string, customName: string) => {
    try {
      await api<{ projects: Project[] }>("rename_project", { projectId, customName: customName || null });
      setStatus("Project renamed");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    }
  };

  const mergeProjects = async (targetId: string, sourceIds: string[]) => {
    try {
      await api<{ projects: Project[] }>("merge_projects", { targetProjectId: targetId, sourceProjectIds: sourceIds });
      setStatus("Projects merged");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    }
  };

  const unmergeProject = async (projectId: string) => {
    try {
      await api<{ projects: Project[] }>("unmerge_project", { projectId });
      setStatus("Project unmerged");
      await refresh(false);
    } catch (error) {
      setStatus(message(error));
    }
  };

  return (
    <main className="app-shell">
      <header className="titlebar">
        <div>
          <h1>MEtR <span className="version-badge">v{appVersion}</span></h1>
          <p>Local LLM usage, subscriptions, and API-equivalent cost.</p>
        </div>
        <div className="actions">
          <button className="icon-button" onClick={() => void refresh(true)} disabled={refreshLoading} title="Refresh">
            <RefreshCw size={17} className={refreshLoading ? "spin" : undefined} />
          </button>
          <button
            className="icon-button"
            onClick={async () => {
              setUpdateCheckLoading(true);
              try {
                await checkForUpdates(true);
              } finally {
                setUpdateCheckLoading(false);
              }
            }}
            disabled={updateCheckLoading}
            title="Check for Updates"
          >
            <Download size={17} className={updateCheckLoading ? "spin" : undefined} />
          </button>
          <button className="primary-button" onClick={rescanAll} disabled={scanLoading || fullScanLoading}>
            <Activity size={16} className={scanLoading ? "spin" : undefined} />
            {scanLoading ? "Scanning..." : "Scan New"}
          </button>
          <button className="secondary-button" onClick={fullRescanAll} disabled={scanLoading || fullScanLoading}>
            <Database size={16} className={fullScanLoading ? "spin" : undefined} />
            {fullScanLoading ? "Rescanning..." : "Full Rescan"}
          </button>
        </div>
      </header>

      <nav className="tabs">
        <button className={activeTab === "all" ? "active" : ""} onClick={() => setActiveTab("all")}>
          All
        </button>
        {providerTabs.map((tab) => (
          <button key={tab.id} className={activeTab === tab.id ? "active" : ""} onClick={() => setActiveTab(tab.id)}>
            {tab.label}
          </button>
        ))}
        <button className={activeTab === "settings" ? "active" : ""} onClick={() => setActiveTab("settings")}>
          <Settings size={15} />
          Settings
        </button>
      </nav>

      <div className="status-line">
        <span className="status-message">{(refreshLoading || scanLoading || fullScanLoading || syncLoading || projectRootLoading || pricingLoading || sourceLoading || detectLoading || updateCheckLoading || subscriptionLoading) ? <span className="spinner" /> : null}{status}</span>
        <span className="privacy">
          {syncStatus?.logged_in ? (
            <><Cloud size={14} /> Connected to {syncStatus.server_url.replace(/^https:\/\//, "")}</>
          ) : (
            <><ShieldCheck size={14} /> Local database only</>
          )}
        </span>
      </div>

      {activeTab === "settings" ? (
        <ErrorBoundary fallback={<ErrorView />}>
          <SettingsView
            sources={sources}
            detected={detected}
            subscriptions={subscriptions}
            providers={summary.providers}
            pricing={pricing}
            missingModels={missingModels}
            manualPath={manualPath}
            setManualPath={setManualPath}
            subForm={subForm}
            setSubForm={setSubForm}
            newPriceForm={newPriceForm}
            setNewPriceForm={setNewPriceForm}
            runDetection={runDetection}
            addDetected={addDetected}
            addManual={addManual}
            addSubscription={addSubscription}
            saveSubscription={saveSubscription}
            cancelSubscriptionEdit={cancelSubscriptionEdit}
            deleteSubscription={deleteSubscription}
            startSubscriptionEdit={startSubscriptionEdit}
            editingSubId={editingSubId}
            removeSource={removeSource}
            syncStatus={syncStatus}
            syncForm={syncForm}
            setSyncForm={setSyncForm}
            syncLoading={syncLoading}
            scanLoading={scanLoading}
            fullScanLoading={fullScanLoading}
            sourceLoading={sourceLoading}
            detectLoading={detectLoading}
            projectRootLoading={projectRootLoading}
            pricingLoading={pricingLoading}
            subscriptionLoading={subscriptionLoading}
            projectRoot={projectRoot}
            onProjectRootChange={updateProjectRoot}
            onProjectRootCommit={commitProjectRoot}
            onRebuildProjects={doRebuildProjects}
            projects={projects}
            onRenameProject={renameProject}
            onMergeProjects={mergeProjects}
            onUnmergeProject={unmergeProject}
            onLogin={doLogin}
            onLogout={doLogout}
            onSync={doSync}
            onFullResync={doFullResync}
            onPullPricing={doPullPricing}
            onPushPricing={doPushPricing}
            onAddLocalPricing={addLocalPricing}
            onClearAllData={clearAllData}
            clearLoading={clearLoading}
          />
        </ErrorBoundary>
      ) : (
        <ErrorBoundary fallback={<ErrorView />}>
          <DashboardView
            summary={summary}
            provider={activeProvider}
            projects={filteredProjects}
            sessions={paginatedSessions.sessions}
            totalSessionCount={paginatedSessions.total_count}
            sessionPage={sessionPage}
            sessionsPerPage={SESSIONS_PER_PAGE}
            onPageChange={setSessionPage}
            empty={(sources || []).length === 0 && (summary?.totals?.total_tokens || 0) === 0}
            goSettings={() => setActiveTab("settings")}
          />
        </ErrorBoundary>
      )}
    </main>
  );
}

function DashboardView({
  summary,
  provider,
  projects,
  sessions,
  totalSessionCount,
  sessionPage,
  sessionsPerPage,
  onPageChange,
  empty,
  goSettings
}: {
  summary: DashboardSummary;
  provider?: ProviderSummary;
  projects: ProjectSummary[];
  sessions: SessionSummary[];
  totalSessionCount: number;
  sessionPage: number;
  sessionsPerPage: number;
  onPageChange: (page: number) => void;
  empty: boolean;
  goSettings: () => void;
}) {
  const source = provider
    ? {
        api: provider.api_equivalent_cost,
        sub: provider.subscription_amount,
        savings: provider.net_savings_vs_api,
        totals: provider.totals,
        progress: provider.subscription_amount ? provider.api_equivalent_cost / provider.subscription_amount : null
      }
    : {
        api: summary.api_equivalent_total,
        sub: summary.subscriptions_total,
        savings: summary.net_savings_vs_api,
        totals: summary.totals,
        progress: summary.break_even_progress
      };

  if (empty) {
    return (
      <section className="empty-state">
        <Database size={42} />
        <h2>No usage indexed yet</h2>
        <p>Add or detect local LLM log folders, then run a scan. Your data stays on this machine.</p>
        <button className="primary-button" onClick={goSettings}>
          <FolderPlus size={16} />
          Configure sources
        </button>
      </section>
    );
  }

  return (
    <>
      <section className="metric-grid">
        <Metric label="Cached tokens" value={compact(cachedTotal(source.totals))} detail="Cache reads, writes, and cached input" />
        <Metric label="Input tokens" value={compact(effectiveInputTotal(source.totals))} detail="Non-cached input" />
        <Metric label="Output tokens" value={compact(source.totals.output_tokens)} detail="Generated tokens" />
        <Metric label="Total tokens" value={compact(source.totals.total_tokens)} detail="Cached, input, output, and other" />
        <Metric label="API-equivalent usage" value={money(source.api)} detail="Priced local token usage" />
        <Metric label="Subscription paid" value={money(source.sub)} detail="Configured monthly amount" />
      </section>

      <section className="split">
        <div className="panel">
          <h2>Token Breakdown</h2>
          <TokenBars totals={source.totals} />
        </div>
        <div className="panel">
          <h2>Break-Even</h2>
          <div className="progress-track">
            <div className="progress-fill" style={{ width: `${Math.min((source.progress ?? 0) * 100, 180)}%` }} />
          </div>
          <p className="big-number">{source.progress == null ? "No subscription" : percent(source.progress)}</p>
          <p className="muted">
            {source.progress == null
              ? "Add a subscription to compare fixed fee against API-equivalent usage."
              : source.progress >= 1
                ? `${money(source.savings)} ahead versus API pricing.`
                : `${money(source.sub - source.api)} until break-even.`}
          </p>
        </div>
      </section>

      <section className="panel">
        <h2>Projects</h2>
        <table>
          <thead>
            <tr>
              <th>Project</th>
              <th>Tokens</th>
              <th>Mix</th>
              <th>API Cost</th>
              <th>Indexed Span</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {projects.map((project) => (
              <tr key={project.id}>
                <td>
                  <strong title={project.path ?? undefined}>{project.display_name}</strong>
                  <span title={project.path ?? undefined}>{provider ? folderHint(project.path) : providerLabel(project.provider_id)}</span>
                </td>
                <td>{compact(project.totals.total_tokens)}</td>
                <td>{tokenMix(project.totals)}</td>
                <td>{money(project.api_equivalent_cost)}</td>
                <td>{durationLabel(project.first_seen, project.last_seen)}</td>
                <td>
                  {project.path ? (
                    <button
                      className="icon-button"
                      title="Open project folder"
                      onClick={() => void api("open_project_path", { path: project.path })}
                    >
                      <FolderOpen size={15} />
                    </button>
                  ) : null}
                </td>
              </tr>
            ))}
            {projects.length === 0 && <EmptyRow colSpan={6} text="No project-level usage found yet." />}
          </tbody>
        </table>
      </section>

      <section className="panel">
        <h2>Recent Model Calls ({totalSessionCount} total)</h2>
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Project</th>
              <th>Type</th>
              <th>Model</th>
              <th>Cached</th>
              <th>Input</th>
              <th>Output</th>
              <th>Total</th>
              <th>API Cost</th>
              <th>Confidence</th>
            </tr>
          </thead>
          <tbody>
            {sessions.map((session) => (
              <tr key={session.id}>
                <td>{date(session.timestamp)}</td>
                <td title={session.project_path ?? undefined}>{session.project_name ?? "—"}</td>
                <td>{session.event_type ? <span className="pill info">{session.event_type}</span> : "—"}</td>
                <td>{session.model ?? "—"}</td>
                <td><TokenCell value={session.cached_tokens} cost={session.cached_cost} total={session.total_tokens} /></td>
                <td><TokenCell value={session.effective_input_tokens} cost={session.input_cost} total={session.total_tokens} /></td>
                <td><TokenCell value={session.output_tokens} cost={session.output_cost} total={session.total_tokens} /></td>
                <td>{compact(session.total_tokens)}</td>
                <td>{session.api_equivalent_cost == null ? "—" : money(session.api_equivalent_cost)}</td>
                <td><span className={`pill ${session.confidence}`}>{session.confidence}</span></td>
              </tr>
            ))}
            {sessions.length === 0 && <EmptyRow colSpan={10} text="No model calls indexed yet." />}
          </tbody>
          {sessions.length > 0 && (
            <tfoot>
              <tr>
                <td colSpan={4}>Visible page total</td>
                <td><TokenCell value={sumSessions(sessions, "cached_tokens")} cost={sumNullable(sessions, "cached_cost")} total={sumSessions(sessions, "total_tokens")} /></td>
                <td><TokenCell value={sumSessions(sessions, "effective_input_tokens")} cost={sumNullable(sessions, "input_cost")} total={sumSessions(sessions, "total_tokens")} /></td>
                <td><TokenCell value={sumSessions(sessions, "output_tokens")} cost={sumNullable(sessions, "output_cost")} total={sumSessions(sessions, "total_tokens")} /></td>
                <td>{compact(sumSessions(sessions, "total_tokens"))}</td>
                <td>{money(sessions.reduce((sum, s) => sum + (s.api_equivalent_cost ?? 0), 0))}</td>
                <td></td>
              </tr>
            </tfoot>
          )}
        </table>
        {totalSessionCount > sessionsPerPage && (
          <div style={{ marginTop: 12, display: "flex", gap: 6, justifyContent: "center", alignItems: "center" }}>
            <button className="secondary-button" disabled={sessionPage <= 1} onClick={() => onPageChange(sessionPage - 1)}>← Prev</button>
            <span className="muted">Page {sessionPage} of {Math.ceil(totalSessionCount / sessionsPerPage)}</span>
            <button className="secondary-button" disabled={sessionPage * sessionsPerPage >= totalSessionCount} onClick={() => onPageChange(sessionPage + 1)}>Next →</button>
          </div>
        )}
      </section>
    </>
  );
}

function ProjectManager(props: {
  projects: Project[];
  onRename: (projectId: string, customName: string) => void;
  onMerge: (targetId: string, sourceIds: string[]) => void;
  onUnmerge: (projectId: string) => void;
}) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());

  const startRename = (project: Project) => {
    setEditingId(project.id);
    setEditName(project.custom_name ?? project.display_name);
  };

  const saveRename = (projectId: string) => {
    props.onRename(projectId, editName);
    setEditingId(null);
  };

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const doMerge = () => {
    const ids = Array.from(selectedIds);
    if (ids.length < 2) return;
    const target = ids[0];
    const sources = ids.slice(1);
    props.onMerge(target, sources);
    setSelectedIds(new Set());
  };

  return (
    <div>
      <div className="form-row" style={{ marginBottom: 12 }}>
        <button className="secondary-button" onClick={doMerge} disabled={selectedIds.size < 2}>
          Merge selected ({selectedIds.size})
        </button>
        <span className="muted">Select 2+ projects; first selection becomes the main one.</span>
      </div>
      <table>
        <thead>
          <tr>
            <th></th>
            <th>Name</th>
            <th>Provider</th>
            <th>Path</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {props.projects.map((project) => (
            <tr key={project.id}>
              <td>
                <input
                  type="checkbox"
                  checked={selectedIds.has(project.id)}
                  onChange={() => toggleSelect(project.id)}
                />
              </td>
              <td>
                {editingId === project.id ? (
                  <input
                    value={editName}
                    onChange={(e) => setEditName(e.target.value)}
                    onBlur={() => saveRename(project.id)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") saveRename(project.id);
                      if (e.key === "Escape") setEditingId(null);
                    }}
                    autoFocus
                  />
                ) : (
                  <span title={project.path ?? undefined} style={{ cursor: "pointer" }} onClick={() => startRename(project)}>
                    {project.effective_name}
                    {project.custom_name && <span className="muted" style={{ marginLeft: 6 }}>(auto: {project.display_name})</span>}
                  </span>
                )}
              </td>
              <td>{project.provider_id}</td>
              <td>
                <span className="muted" title={project.path ?? undefined}>
                  {project.path ? project.path.split("/").slice(-3).join("/") : "—"}
                </span>
              </td>
              <td>
                {project.merged_into_project_id ? (
                  <button className="secondary-button" onClick={() => props.onUnmerge(project.id)}>
                    Unmerge
                  </button>
                ) : (
                  <button className="icon-button" onClick={() => startRename(project)} title="Rename">
                    <Pencil size={14} />
                  </button>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

type ReconcileRow = {
  provider: string;
  local_events: number;
  local_synced: number;
  pending: number;
  server_events: number;
  server_minus_synced: number;
};
type ReconcileResult = {
  providers: ReconcileRow[];
  duplicates_on_this_device: { provider_id: string; lines: number; extra_rows: number }[];
  duplicates_across_devices: { provider_id: string; lines: number; rows: number }[];
};

function ServerCheck() {
  const [result, setResult] = useState<ReconcileResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const run = async () => {
    setLoading(true);
    setError(null);
    setResult(null);
    try {
      setResult(await api<ReconcileResult>("reconcile_with_server"));
    } catch (e) {
      setError(message(e));
    } finally {
      setLoading(false);
    }
  };
  const allAgree = result?.providers.every((row) => row.server_minus_synced === 0);
  const waiting = result?.providers.reduce((sum, row) => sum + row.pending, 0) ?? 0;
  return (
    <div className="server-check">
      <div className="form-row">
        <button className="secondary-button" onClick={run} disabled={loading}>
          {loading ? "Checking..." : "Check against server"}
        </button>
      </div>
      {error && <p style={{ color: "#e11d48" }}>{error}</p>}
      {result && result.providers.length === 0 && <p>Nothing to compare yet: no model calls on this machine or the server.</p>}
      {result && result.providers.length > 0 && (
        <>
          <table>
            <thead>
              <tr>
                <th>Provider</th>
                <th>On this machine</th>
                <th>Uploaded</th>
                <th>Waiting</th>
                <th>On server</th>
                <th>Difference</th>
              </tr>
            </thead>
            <tbody>
              {result.providers.map((row) => (
                <tr key={row.provider}>
                  <td>{providerLabel(row.provider)}</td>
                  <td>{row.local_events.toLocaleString()}</td>
                  <td>{row.local_synced.toLocaleString()}</td>
                  <td>{row.pending.toLocaleString()}</td>
                  <td>{row.server_events.toLocaleString()}</td>
                  <td style={{ color: row.server_minus_synced === 0 ? undefined : "#b45309" }}>
                    {row.server_minus_synced > 0 ? "+" : ""}
                    {row.server_minus_synced.toLocaleString()}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <p style={{ fontSize: "0.9em" }}>
            {allAgree
              ? "The server holds exactly the calls uploaded from this machine."
              : "Difference = on server minus uploaded. Positive: the server keeps rows this machine has since removed (e.g. duplicates cleaned up locally). Negative: uploads missing."}
            {waiting > 0 ? ` ${waiting.toLocaleString()} call(s) on this machine are not uploaded yet.` : ""}
            {" "}
            {result.duplicates_on_this_device.length === 0
              ? "No duplicate lines for this machine on the server."
              : `Duplicate lines on the server for this machine: ${result.duplicates_on_this_device.map((d) => `${providerLabel(d.provider_id)} ${d.extra_rows}`).join(", ")}.`}
          </p>
        </>
      )}
    </div>
  );
}

function StartAtLogin() {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api<boolean>("get_autostart").then(setEnabled).catch((e) => setError(message(e)));
  }, []);
  const toggle = async () => {
    if (enabled === null) return;
    try {
      setEnabled(await api<boolean>("set_autostart", { enabled: !enabled }));
      setError(null);
    } catch (e) {
      setError(message(e));
    }
  };
  return (
    <div className="form-row">
      <label>
        <input type="checkbox" checked={enabled ?? false} disabled={enabled === null} onChange={toggle} />{" "}
        Start METR at login (minimized), so usage is tracked without opening it
      </label>
      {error && <p style={{ color: "#e11d48" }}>{error}</p>}
    </div>
  );
}

function SettingsView(props: {
  sources: Source[];
  detected: DetectedSource[];
  subscriptions: Subscription[];
  providers: ProviderSummary[];
  pricing: PricingEntry[];
  missingModels: MissingModel[];
  manualPath: string;
  setManualPath: (value: string) => void;
  subForm: SubscriptionForm;
  setSubForm: (value: SubscriptionForm) => void;
  newPriceForm: Record<string, PriceDraft>;
  setNewPriceForm: (value: Record<string, PriceDraft>) => void;
  runDetection: () => void;
  addDetected: (source: DetectedSource) => void;
  addManual: () => void;
  addSubscription: () => void;
  saveSubscription: () => void;
  cancelSubscriptionEdit: () => void;
  deleteSubscription: (id: string) => void;
  startSubscriptionEdit: (sub: Subscription) => void;
  editingSubId: string | null;
  removeSource: (id: string) => void;
  syncStatus: SyncStatus | null;
  syncForm: { server_url: string; login: string; password: string };
  setSyncForm: (value: { server_url: string; login: string; password: string }) => void;
  syncLoading: boolean;
  scanLoading: boolean;
  fullScanLoading: boolean;
  sourceLoading: boolean;
  detectLoading: boolean;
  projectRootLoading: boolean;
  pricingLoading: boolean;
  subscriptionLoading: boolean;
  projectRoot: string | null;
  onProjectRootChange: (value: string) => void;
  onProjectRootCommit: (value: string) => void;
  onRebuildProjects: () => void;
  projects: Project[];
  onRenameProject: (projectId: string, customName: string) => void;
  onMergeProjects: (targetId: string, sourceIds: string[]) => void;
  onUnmergeProject: (projectId: string) => void;
  onLogin: () => void;
  onLogout: () => void;
  onSync: () => void;
  onFullResync: () => void;
  onPullPricing: () => void;
  onPushPricing: () => void;
  onAddLocalPricing: (providerId: string, model: string) => void;
  onClearAllData: () => void;
  clearLoading: boolean;
}) {
  return (
    <div className="settings-grid">
      <section className="panel">
        <h2><Cloud size={16} /> Sync Account</h2>
        {props.syncStatus?.logged_in ? (
          <div className="sync-logged-in">
            <p><strong>Logged in:</strong> {props.syncStatus.username}</p>
            <p><strong>Server:</strong> {props.syncStatus.server_url}</p>
            <p><strong>Device:</strong> {props.syncStatus.device_name}</p>
            <p><strong>Last sync:</strong> {date(props.syncStatus.last_sync_at)}</p>
            <p><strong>Last attempt:</strong> {date(props.syncStatus.last_sync_attempt_at)}</p>
            <p><strong>Pending model calls:</strong> {props.syncStatus.pending_events}</p>
            <p style={{ fontSize: "0.9em" }}>New calls are scanned and uploaded every 5 minutes while METR runs, also when its window is minimized.</p>
            <StartAtLogin />
            <ServerCheck />
            {props.syncStatus.sync_error_count - (props.syncStatus.quarantined_count ?? 0) > 0 && (
              <p style={{ color: "#e11d48" }}><strong>Sync errors:</strong> {props.syncStatus.sync_error_count - (props.syncStatus.quarantined_count ?? 0)} event(s) failed to upload; retried on the next sync</p>
            )}
            {(props.syncStatus.quarantined_count ?? 0) > 0 && (
              <p style={{ color: "#b45309" }}><strong>Set aside:</strong> {props.syncStatus.quarantined_count} event(s) rejected by the server. The rest keep uploading; these are retried daily and on Full Resync.</p>
            )}
            {props.syncStatus.last_sync_error && (
              <p style={{ color: "#e11d48", fontSize: "0.9em", whiteSpace: "pre-wrap", wordBreak: "break-word" }}><strong>Last error:</strong> {props.syncStatus.last_sync_error}</p>
            )}
            <div className="form-row">
              <button className="primary-button" onClick={props.onSync} disabled={props.syncLoading}>
                <RefreshCw size={14} className={props.syncLoading ? "spin" : undefined} />
                {props.syncLoading ? "Syncing..." : "Sync Now"}
              </button>
              <button className="secondary-button" onClick={props.onFullResync} disabled={props.syncLoading}>
                <RefreshCw size={14} className={props.syncLoading ? "spin" : undefined} />
                {props.syncLoading ? "Resyncing..." : "Full Resync"}
              </button>
              <button className="secondary-button" onClick={props.onLogout} disabled={props.syncLoading}>
                Logout
              </button>
              <button
                className="secondary-button"
                disabled={props.syncLoading}
                onClick={async () => {
                  try {
                    const info = await api<Record<string, unknown>>("debug_sync_state");
                    const json = JSON.stringify(info, null, 2);
                    await navigator.clipboard.writeText(json);
                    alert("Debug info copied to clipboard. Paste it when reporting an issue.");
                  } catch (e) {
                    alert("Failed to copy debug info: " + message(e));
                  }
                }}
                title="Copy diagnostic info for troubleshooting"
              >
                Copy Debug Info
              </button>
            </div>
          </div>
        ) : (
          <div className="sync-login-form">
            <div className="form-row">
              <input
                type="url"
                value={props.syncForm.server_url}
                onChange={(e) => props.setSyncForm({ ...props.syncForm, server_url: e.target.value })}
                placeholder="https://metr.petarpetkov.com"
              />
            </div>
            <div className="form-row">
              <input
                type="email"
                value={props.syncForm.login}
                onChange={(e) => props.setSyncForm({ ...props.syncForm, login: e.target.value })}
                placeholder="Email or username"
              />
              <input
                type="password"
                value={props.syncForm.password}
                onChange={(e) => props.setSyncForm({ ...props.syncForm, password: e.target.value })}
                placeholder="Password"
              />
            </div>
            <button className="primary-button" onClick={props.onLogin} disabled={props.syncLoading}>
              {props.syncLoading ? "Logging in..." : "Log in"}
            </button>
          </div>
        )}
      </section>

      <section className="panel">
        <h2><FolderOpen size={16} /> Project Root</h2>
        <p className="muted">When a log path sits under this folder, MEtR groups by the first subfolder (e.g. ~/Developer/MEtR). Leave empty to use auto-detection.</p>
        <div className="form-row">
          <input
            type="text"
            value={props.projectRoot ?? ""}
            onChange={(e) => props.onProjectRootChange(e.target.value)}
            onBlur={(e) => props.onProjectRootCommit(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.currentTarget.blur();
                props.onProjectRootCommit(e.currentTarget.value);
              }
            }}
            placeholder="~/Developer"
            disabled={props.projectRootLoading}
          />
          <button
            className="primary-button"
            onClick={props.onRebuildProjects}
            disabled={props.projectRootLoading}
            title="Reclassify all existing events using the current root"
          >
            <RefreshCw size={14} className={props.projectRootLoading ? "spin" : undefined} />
            {props.projectRootLoading ? "Rebuilding..." : "Rebuild Projects"}
          </button>
        </div>
      </section>

      <section className="panel">
        <h2><FolderOpen size={16} /> Projects</h2>
        <p className="muted">Rename auto-detected projects or merge duplicates. Custom names and merges survive Clear All Data. Hover over a name to see the full folder path.</p>
        {props.projects.length === 0 ? (
          <p className="muted">No projects found. Run a scan first.</p>
        ) : (
          <ProjectManager
            projects={props.projects}
            onRename={props.onRenameProject}
            onMerge={props.onMergeProjects}
            onUnmerge={props.onUnmergeProject}
          />
        )}
      </section>

      <section className="panel">
        <h2><Trash2 size={16} /> Danger Zone</h2>
        <p className="muted">Delete all parsed model calls, projects, and conversations. Your source folders and subscriptions stay intact. Project custom names and merges are preserved.</p>
        <button className="secondary-button" onClick={props.onClearAllData} disabled={props.clearLoading} style={{ borderColor: "#ef4444", color: "#ef4444" }}>
          <Trash2 size={14} className={props.clearLoading ? "spin" : undefined} />
          {props.clearLoading ? "Clearing..." : "Clear All Data"}
        </button>
      </section>

      <section className="panel">
        <h2>Sources</h2>
        <div className="form-row">
          <input
            value={props.manualPath}
            onChange={(event) => props.setManualPath(event.target.value)}
            placeholder="Paste a folder path, for example C:\\Users\\you\\.claude"
            disabled={props.sourceLoading}
          />
          <button className="primary-button" onClick={props.addManual} disabled={props.sourceLoading}>
            <FolderPlus size={16} className={props.sourceLoading ? "spin" : undefined} />
            {props.sourceLoading ? "Adding..." : "Add"}
          </button>
        </div>
        <button className="secondary-button" onClick={props.runDetection} disabled={props.detectLoading}>
          <RefreshCw size={14} className={props.detectLoading ? "spin" : undefined} />
          {props.detectLoading ? "Detecting..." : "Detect standard folders"}
        </button>
        <table>
          <thead>
            <tr>
              <th>Name</th>
              <th>Path</th>
              <th>Status</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {props.sources.map((source) => (
              <tr key={source.id}>
                <td>{source.display_name}</td>
                <td><span title={source.path}>{source.path}</span></td>
                <td>{source.last_scan_message ?? source.last_scan_status ?? "Not scanned"}</td>
                <td>
                  <button className="icon-button" onClick={() => props.removeSource(source.id)} title="Remove source">
                    <Trash2 size={15} />
                  </button>
                </td>
              </tr>
            ))}
            {props.sources.length === 0 && <EmptyRow colSpan={4} text="No sources configured." />}
          </tbody>
        </table>
      </section>

      <section className="panel">
        <h2>Detected Folders</h2>
        <table>
          <thead>
            <tr>
              <th>Provider</th>
              <th>Files</th>
              <th>Path</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {props.detected.map((source) => (
              <tr key={source.path}>
                <td>{source.display_name}</td>
                <td>{source.found_file_count}</td>
                <td><span title={source.path}>{source.path}</span></td>
                <td><button className="secondary-button" onClick={() => props.addDetected(source)}>Add</button></td>
              </tr>
            ))}
            {props.detected.length === 0 && <EmptyRow colSpan={4} text="Run detection to find standard provider folders." />}
          </tbody>
        </table>
      </section>

      <section className="panel">
        <h2>Subscriptions</h2>
        <div className="subscription-form" style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(140px, 1fr))", gap: 8, alignItems: "end" }}>
          <label>
            Provider
            <select value={props.subForm.provider_id} onChange={(e) => props.setSubForm({ ...props.subForm, provider_id: e.target.value })}>
              {props.providers.map((p) => (
                <option key={p.provider_id} value={p.provider_id}>{providerLabel(p.provider_id)}</option>
              ))}
              {props.providers.find((p) => p.provider_id === props.subForm.provider_id) ? null : (
                <option value={props.subForm.provider_id}>{props.subForm.provider_id}</option>
              )}
            </select>
          </label>
          <label>
            Account name
            <input value={props.subForm.product_name} onChange={(e) => props.setSubForm({ ...props.subForm, product_name: e.target.value })} placeholder="e.g. ChatGPT" />
          </label>
          <label>
            Amount
            <input type="number" min="0" step="0.01" value={props.subForm.monthly_amount} onChange={(e) => props.setSubForm({ ...props.subForm, monthly_amount: e.target.value })} placeholder="amount" />
          </label>
          <label>
            Currency
            <input value={props.subForm.currency} onChange={(e) => props.setSubForm({ ...props.subForm, currency: e.target.value })} placeholder="USD" />
          </label>
          <label>
            Billing day
            <input type="number" min="1" max="31" value={props.subForm.billing_anchor_day} onChange={(e) => props.setSubForm({ ...props.subForm, billing_anchor_day: e.target.value })} placeholder="billing day" />
          </label>
          <label>
            Start
            <input type="date" value={props.subForm.start_date} onChange={(e) => props.setSubForm({ ...props.subForm, start_date: e.target.value })} />
          </label>
          <label>
            End
            <input type="date" value={props.subForm.end_date} onChange={(e) => props.setSubForm({ ...props.subForm, end_date: e.target.value })} />
          </label>
          <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <input type="checkbox" checked={props.subForm.autorenew} onChange={(e) => props.setSubForm({ ...props.subForm, autorenew: e.target.checked })} />
            Auto-renew
          </label>
          <div style={{ display: "flex", gap: 8 }}>
            <button className="primary-button" onClick={props.editingSubId ? props.saveSubscription : props.addSubscription} disabled={props.subscriptionLoading}>
              <WalletCards size={16} className={props.subscriptionLoading ? "spin" : undefined} />
              {props.subscriptionLoading ? (props.editingSubId ? "Saving..." : "Adding...") : (props.editingSubId ? "Save" : "Add")}
            </button>
            {props.editingSubId && (
              <button className="secondary-button" onClick={props.cancelSubscriptionEdit} disabled={props.subscriptionLoading}>
                Cancel
              </button>
            )}
          </div>
        </div>
        <table>
          <thead>
            <tr>
              <th>Provider</th>
              <th>Account</th>
              <th>Amount</th>
              <th>Anchor</th>
              <th>Start</th>
              <th>End</th>
              <th>Auto-renew</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {props.subscriptions.map((sub) => (
              <tr key={sub.id}>
                <td>{providerLabel(sub.provider_id)}</td>
                <td>{sub.product_name}</td>
                <td>{sub.currency} {sub.monthly_amount.toFixed(2)}</td>
                <td>{sub.billing_anchor_day}</td>
                <td>{sub.start_date}</td>
                <td>{sub.end_date}</td>
                <td>{sub.autorenew ? "Yes" : "No"}</td>
                <td>
                  <button className="icon-button" onClick={() => props.startSubscriptionEdit(sub)} title="Edit subscription">
                    <Settings size={15} />
                  </button>
                  <button className="icon-button" onClick={() => props.deleteSubscription(sub.id)} title="Delete subscription">
                    <Trash2 size={15} />
                  </button>
                </td>
              </tr>
            ))}
            {props.subscriptions.length === 0 && <EmptyRow colSpan={8} text="No subscriptions configured." />}
          </tbody>
        </table>
      </section>

      <section className="panel">
        <h2>Pricing Catalog</h2>
        <div className="form-row">
          <button className="primary-button" onClick={props.onPullPricing} disabled={props.pricingLoading || !props.syncStatus?.logged_in} title={props.syncStatus?.logged_in ? "Pull latest prices from central server" : "Log in to sync first"}>
            <RefreshCw size={14} className={props.pricingLoading ? "spin" : undefined} />
            {props.pricingLoading ? "Pulling..." : "Pull from Server"}
          </button>
          <button className="secondary-button" onClick={props.onPushPricing} disabled={props.pricingLoading || !props.syncStatus?.logged_in} title={props.syncStatus?.logged_in ? "Push local prices to central server" : "Log in to sync first"}>
            <Cloud size={14} className={props.pricingLoading ? "spin" : undefined} />
            {props.pricingLoading ? "Pushing..." : "Push to Server"}
          </button>
        </div>
        {!props.syncStatus?.logged_in && (
          <p className="muted">Log in to Sync Account above to fetch or contribute prices.</p>
        )}

        {props.missingModels.length > 0 && (
          <>
            <h3 style={{ marginTop: 16, marginBottom: 8 }}>Missing Prices ({props.missingModels.length} model{props.missingModels.length !== 1 ? "s" : ""})</h3>
            <table>
              <thead>
                <tr>
                  <th>Provider</th>
                  <th>Model</th>
                  <th>Model Calls</th>
                  <th>Input / 1M</th>
                  <th>Output / 1M</th>
                  <th>Cached / 1M</th>
                  <th>Cache Write / 1M</th>
                  <th>Cache Read / 1M</th>
                  <th></th>
                </tr>
              </thead>
              <tbody>
                {props.missingModels.map((m) => {
                  const key = `${m.provider_id}::${m.model}`;
                  const form = props.newPriceForm[key] ?? emptyPriceDraft();
                  return (
                    <tr key={key}>
                      <td>{m.provider_id}</td>
                      <td>{m.model}</td>
                      <td>{m.event_count}</td>
                      <td>
                        <input
                          type="number"
                          step="0.01"
                          style={{ width: 80 }}
                          value={form.input}
                          placeholder="$"
                          onChange={(e) =>
                            props.setNewPriceForm({
                              ...props.newPriceForm,
                              [key]: { ...form, input: e.target.value },
                            })
                          }
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          step="0.01"
                          style={{ width: 80 }}
                          value={form.output}
                          placeholder="$"
                          onChange={(e) =>
                            props.setNewPriceForm({
                              ...props.newPriceForm,
                              [key]: { ...form, output: e.target.value },
                            })
                          }
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          step="0.01"
                          style={{ width: 80 }}
                          value={form.cached}
                          placeholder="optional"
                          onChange={(e) =>
                            props.setNewPriceForm({
                              ...props.newPriceForm,
                              [key]: { ...form, cached: e.target.value },
                            })
                          }
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          step="0.01"
                          style={{ width: 80 }}
                          value={form.cacheWrite}
                          placeholder="optional"
                          onChange={(e) =>
                            props.setNewPriceForm({
                              ...props.newPriceForm,
                              [key]: { ...form, cacheWrite: e.target.value },
                            })
                          }
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          step="0.01"
                          style={{ width: 80 }}
                          value={form.cacheRead}
                          placeholder="optional"
                          onChange={(e) =>
                            props.setNewPriceForm({
                              ...props.newPriceForm,
                              [key]: { ...form, cacheRead: e.target.value },
                            })
                          }
                        />
                      </td>
                      <td>
                        <button
                          className="secondary-button"
                          disabled={props.pricingLoading || !form.input || !form.output}
                          onClick={() => props.onAddLocalPricing(m.provider_id, m.model)}
                        >
                          Add
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </>
        )}

        <h3 style={{ marginTop: 16, marginBottom: 8 }}>Known Prices ({props.pricing.length})</h3>
        <table>
          <thead>
            <tr>
              <th>Provider</th>
              <th>Model</th>
              <th>Input / 1M</th>
              <th>Output / 1M</th>
              <th>Cached / 1M</th>
              <th>Cache Write / 1M</th>
              <th>Cache Read / 1M</th>
            </tr>
          </thead>
          <tbody>
            {props.pricing.map((entry) => (
              <tr key={entry.id}>
                <td>{entry.provider_id}</td>
                <td>{entry.model}</td>
                <td>{price(entry.input_per_1m)}</td>
                <td>{price(entry.output_per_1m)}</td>
                <td>{price(entry.cached_input_per_1m)}</td>
                <td>{price(entry.cache_write_per_1m)}</td>
                <td>{price(entry.cache_read_per_1m)}</td>
              </tr>
            ))}
            {props.pricing.length === 0 && <EmptyRow colSpan={7} text="No prices loaded. Pull from server or add manually." />}
          </tbody>
        </table>
      </section>
    </div>
  );
}

class ErrorBoundary extends React.Component<{ children: React.ReactNode; fallback: React.ReactNode }, { hasError: boolean }> {
  constructor(props: { children: React.ReactNode; fallback: React.ReactNode }) {
    super(props);
    this.state = { hasError: false };
  }
  static getDerivedStateFromError() {
    return { hasError: true };
  }
  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    console.error("[MEtR] Render error:", error, info);
  }
  render() {
    if (this.state.hasError) {
      return this.props.fallback;
    }
    return this.props.children;
  }
}

function ErrorView() {
  return (
    <section className="empty-state" style={{ minHeight: "auto", padding: 40 }}>
      <AlertCircle size={42} color="#ef4444" />
      <h2>Something went wrong</h2>
      <p>The app encountered an error while rendering. Try restarting MEtR.</p>
      <button className="primary-button" onClick={() => window.location.reload()}>
        Reload App
      </button>
    </section>
  );
}

function Metric({ label, value, detail }: { label: string; value: string; detail: string }) {
  return (
    <div className="metric">
      <span>{label}</span>
      <strong>{value}</strong>
      <small>{detail}</small>
    </div>
  );
}

function TokenBars({ totals }: { totals: UsageTotals }) {
  const safe = totals || emptyTotals();
  const rows = [
    ["Cached", cachedTotal(safe)],
    ["Input", effectiveInputTotal(safe)],
    ["Output", safe.output_tokens],
    ["Reasoning/tool", safe.reasoning_tokens + safe.tool_tokens],
    ["Unknown", safe.unknown_tokens]
  ] as const;
  const max = Math.max(...rows.map(([, value]) => value), 1);
  return (
    <div className="token-bars">
      {rows.map(([label, value]) => (
        <div className="bar-row" key={label}>
          <span>{label}</span>
          <div><i style={{ width: `${(value / max) * 100}%` }} /></div>
          <strong>{compact(value)}</strong>
        </div>
      ))}
    </div>
  );
}

function TokenCell({ value, cost, total }: { value: number; cost: number | null; total: number }) {
  const pct = total > 0 ? value / total : 0;
  return (
    <span className="token-cell">
      <strong>{compact(value)}</strong>
      <small>{cost == null ? "—" : money(cost)} · {percentPrecise(pct)}</small>
    </span>
  );
}

function EmptyRow({ colSpan, text }: { colSpan: number; text: string }) {
  return (
    <tr>
      <td colSpan={colSpan} className="table-empty">{text}</td>
    </tr>
  );
}

async function api<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return invoke<T>(command, args);
}

function emptyTotals(): UsageTotals {
  return {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cache_write_tokens: 0,
    cache_read_tokens: 0,
    reasoning_tokens: 0,
    tool_tokens: 0,
    unknown_tokens: 0,
    total_tokens: 0
  };
}

function money(value: number, currency = "USD") {
  if (Math.abs(value) > 0 && Math.abs(value) < 0.01) return `<${currency}0.01`;
  return new Intl.NumberFormat(undefined, { style: "currency", currency }).format(value);
}

function price(value: number | null) {
  return value == null ? "Unknown" : money(value);
}

function compact(value: number) {
  return new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 }).format(value);
}

function percent(value: number) {
  return new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 0 }).format(value);
}

function percentPrecise(value: number) {
  return new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 1 }).format(value);
}

const DISPLAY_TIME_ZONE = "Asia/Dubai";

function formatDateInput(d: Date) {
  const year = d.getFullYear();
  const month = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

function defaultSubscriptionDates() {
  const start = new Date();
  start.setHours(0, 0, 0, 0);
  const end = new Date(start);
  end.setMonth(end.getMonth() + 1);
  end.setDate(end.getDate() - 1);
  return { start: formatDateInput(start), end: formatDateInput(end) };
}

function date(value: string | null) {
  if (!value) return "Never";
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) return "Invalid date";
  return new Intl.DateTimeFormat(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
    timeZone: DISPLAY_TIME_ZONE,
  }).format(parsed);
}

/** " Newest call: Claude Oct 29, 2026, 10:23 AM; …" so "imported 0" is not mistaken for a broken scan. */
function newestCallsText(newest?: Record<string, string>) {
  const entries = Object.entries(newest ?? {}).sort(([, a], [, b]) => (Date.parse(b) || 0) - (Date.parse(a) || 0));
  if (entries.length === 0) return " No model calls found on this machine yet.";
  return ` Newest call: ${entries.map(([provider, ts]) => `${providerLabel(provider)} ${date(ts)}`).join("; ")}.`;
}

function providerLabel(providerId: string) {
  switch (providerId) {
    case "openai":
      return "OpenAI / Codex";
    case "anthropic":
      return "Claude";
    case "google":
      return "Gemini";
    case "cursor":
      return "Cursor";
    case "cline":
      return "Cline / Roo Code";
    case "continue":
      return "Continue";
    case "aider":
      return "Aider";
    case "kimi":
      return "Kimi / Moonshot";
    case "ollama":
      return "Ollama";
    case "lmstudio":
      return "LM Studio";
    case "generic":
      return "Generic";
    default:
      return providerId;
  }
}

function folderHint(path: string | null) {
  if (!path) return "Folder unavailable";
  const parts = path.split(/[\\/]/).filter(Boolean);
  if (parts.length <= 1) return path;
  return parts.slice(-2).join(" / ");
}

function tokenMix(totals: UsageTotals) {
  const safe = totals || emptyTotals();
  return `Cached ${compact(cachedTotal(safe))}  In ${compact(effectiveInputTotal(safe))}  Out ${compact(safe.output_tokens)}`;
}

function effectiveInputTotal(totals: UsageTotals) {
  return Math.max(0, totals.input_tokens - totals.cached_input_tokens);
}

function cachedTotal(totals: UsageTotals) {
  return totals.cached_input_tokens + totals.cache_read_tokens + totals.cache_write_tokens;
}

function sumSessions(sessions: SessionSummary[], key: "cached_tokens" | "effective_input_tokens" | "output_tokens" | "total_tokens") {
  return sessions.reduce((sum, session) => sum + session[key], 0);
}

function sumNullable(sessions: SessionSummary[], key: "cached_cost" | "input_cost" | "output_cost" | "other_cost") {
  let hasAny = false;
  const total = sessions.reduce((sum, session) => {
    const value = session[key];
    if (value == null) return sum;
    hasAny = true;
    return sum + value;
  }, 0);
  return hasAny ? total : null;
}

function durationLabel(firstSeen: string | null, lastSeen: string | null) {
  if (!firstSeen || !lastSeen) return "Unknown";
  const start = new Date(firstSeen).getTime();
  const end = new Date(lastSeen).getTime();
  if (Number.isNaN(start) || Number.isNaN(end)) return "Invalid";
  const diff = Math.max(0, end - start);
  if (Number.isNaN(diff)) return "Invalid";
  const days = Math.floor(diff / 86_400_000);
  if (days >= 1) return `${days}d`;
  const hours = Math.floor(diff / 3_600_000);
  if (hours >= 1) return `${hours}h`;
  const mins = Math.floor(diff / 60_000);
  if (mins >= 1) return `${mins}m`;
  return "< 1m";
}

function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
