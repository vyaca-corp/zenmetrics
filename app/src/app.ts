// Shared state and actions used by the views.
import { api, type Config, type Status, type Break } from "./api.ts";
import { errorToast, toast, confirmDialog, h, sheet, type Sheet } from "./dom.ts";
import { fmtRangeHM, fmtTs, plural } from "./fmt.ts";

type Listener = () => void;

class AppState {
  cfg!: Config;
  status: Status | null = null;
  private listeners: Listener[] = [];
  private cfgListeners: Listener[] = [];

  // hooks the shell fills in (avoids import cycles between views and dialogs)
  showDay: (day: string) => void = () => {};
  openAsk: () => void = () => {};
  openBreakEditor: (b?: Break) => void = () => {};
  openBreakNow: () => void = () => {};
  openSettings: (tab?: string) => void = () => {};
  openSetup: () => void = () => {};

  async init() {
    this.cfg = await api.get_config();
    this.applyTheme();
  }

  /** Called whenever stats/timeline data may have changed. */
  onData(fn: Listener) { this.listeners.push(fn); }
  /** Called when settings change. */
  onConfig(fn: Listener): () => void {
    this.cfgListeners.push(fn);
    return () => (this.cfgListeners = this.cfgListeners.filter((f) => f !== fn));
  }

  dataChanged() { this.listeners.forEach((f) => f()); }

  setConfig(cfg: Config) {
    this.cfg = cfg;
    this.applyTheme();
    this.cfgListeners.forEach((f) => f());
    this.dataChanged();
  }

  async update(patch: Parameters<typeof api.update_config>[0]) {
    try {
      this.setConfig(await api.update_config(patch));
    } catch (e) {
      errorToast(e);
    }
  }

  applyTheme() {
    const t = this.cfg.theme;
    if (t === "system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.setAttribute("data-theme", t);
  }

  isDark() {
    const t = this.cfg.theme;
    return t === "dark" || (t === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
  }

  toggleTheme() {
    return this.update({ theme: this.isDark() ? "light" : "dark" });
  }

  async setRunning(on: boolean) {
    try {
      this.status = await api.set_running(on);
      this.cfg.autostart = on;
      toast(on ? "Automatic breaks on" : "Automatic breaks off");
      this.dataChanged();
    } catch (e) {
      errorToast(e);
    }
  }

  async skipNext() {
    const b = await api.skip_next();
    toast(b ? `Skipping the ${fmtTs(b[0])} break` : "No more breaks today", b ? { label: "Undo", run: () => this.unskip() } : undefined);
    this.status = await api.status();
    this.dataChanged();
  }

  async unskip() {
    const n = await api.unskip_today();
    toast(n ? `${plural(n, "break")} back on` : "Nothing to bring back");
    this.status = await api.status();
    this.dataChanged();
  }

  async skipToday() {
    const n = await api.skip_today();
    toast(n ? `Skipping ${plural(n, "break")} today` : "No more breaks today", n ? { label: "Undo", run: () => this.unskip() } : undefined);
    this.status = await api.status();
    this.dataChanged();
  }

  async saveBreak(start: string, end: string, replace?: Break): Promise<boolean> {
    try {
      this.setConfig(await api.add_break(start, end, replace));
      toast(`Saved: ${fmtRangeHM(start, end)}`);
      return true;
    } catch (e) {
      errorToast(e);
      return false;
    }
  }

  async removeBreak(b: Break) {
    try {
      this.setConfig(await api.remove_break(b.start, b.end));
      toast(`Break removed: ${fmtRangeHM(b.start, b.end)}`);
    } catch (e) {
      errorToast(e);
    }
  }

  /** Actions that need TeamLogger control — the Rust core explains they're not ready. */
  async notYet(action: string) {
    try {
      await api.not_yet(action);
    } catch (e) {
      errorToast(e);
    }
  }

  // ------------------------------------------------ TeamLogger connection
  /** null until the first check. */
  connected: boolean | null = null;
  connecting = false;
  /** What TeamLogger itself is doing, while connected: "working" | "break" | "meeting" | … */
  tlState = "unknown";
  private connListeners: Listener[] = [];
  private notConnectedSheet: Sheet | null = null;

  onConnection(fn: Listener) { this.connListeners.push(fn); }

  async checkConnection() {
    try {
      const st = await api.teamlogger_status();
      this.tlState = st.state ?? "unknown";
      this.setConnected(st.connected);
    } catch { /* checked again in a few seconds */ }
  }

  /** From the regular check or the core's event. Losing the connection shows a pop-up. */
  setConnected(ok: boolean) {
    const was = this.connected;
    this.connected = ok;
    this.connListeners.forEach((f) => f());
    if (ok) {
      this.notConnectedSheet?.close();
    } else if (was !== false && !this.connecting && this.cfg.onboarded) {
      this.showNotConnected();
    }
  }

  private showNotConnected() {
    if (this.notConnectedSheet) return;
    const s = sheet({ onClose: () => (this.notConnectedSheet = null) });
    this.notConnectedSheet = s;
    s.body.append(
      h("h2", { class: "dialog-title" }, "TeamLogger isn't connected"),
      h("div", { class: "sub" },
        "ZenMetrics can't take or end your breaks in TeamLogger until it's connected. " +
        "Connecting restarts TeamLogger once — its timer pauses for a few seconds."),
      h("div", { class: "row" },
        h("button", { class: "btn primary", style: "flex:1", on: { click: () => { s.close(); this.connect(); } } }, "Connect now"),
        h("button", { class: "btn soft", on: { click: s.close } }, "Not now")),
    );
  }

  /** One click: you agreed to the restart in setup, so no second confirmation. */
  async connect() {
    if (this.connecting) return;
    if (!this.cfg.control_consent) {
      const ok = await confirmDialog(
        "Connect TeamLogger?",
        "TeamLogger restarts once so this app can press its buttons. Its timer pauses for a few seconds.",
        "Connect",
      );
      if (!ok) return;
      this.setConfig(await api.update_config({ control_consent: true }));
    }
    await this.connectNow();
  }

  async breakNow(minutes: number) {
    try {
      this.status = await api.break_now(minutes);
      toast(`On break for ${minutes} min`);
      this.dataChanged();
    } catch (e) { errorToast(e); }
  }

  async resumeNow() {
    try {
      this.status = await api.resume_now();
      toast("Back to work");
      this.dataChanged();
    } catch (e) { errorToast(e); }
  }

  async extend(minutes: number) {
    try {
      this.status = await api.extend_break(minutes);
      toast(`Break extended by ${minutes} min`);
    } catch (e) { errorToast(e); }
  }

  async phoneTest() {
    try {
      this.setConfig(await api.phone_test());
      toast("Test sent to your phone");
    } catch (e) { errorToast(e); }
  }

  /** Restart TeamLogger with its control port (consent already given). */
  async connectNow(): Promise<boolean> {
    if (!this.cfg.control_consent) {
      toast("Allow this app to restart TeamLogger first (setup step 3 / Settings)");
      return false;
    }
    this.connecting = true;
    this.connListeners.forEach((f) => f());
    try {
      toast(await api.connect_teamlogger());
      return true;
    } catch (e) {
      errorToast(e);
      return false;
    } finally {
      this.connecting = false;
      await this.checkConnection(); // update the button straight away, not in 5 s
    }
  }
}

export const app = new AppState();
