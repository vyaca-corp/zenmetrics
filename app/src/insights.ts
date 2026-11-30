// Insights (no AI — everything is calculated by the core from your own data):
// the weekly summary + suggestions card on Today, and the question chips on Stats.
import { api, type Answer, type Insights, type Question, type Tip, type TipAction } from "./api.ts";
import { app } from "./app.ts";
import { clear, errorToast, h, icon, sheet, toast } from "./dom.ts";

/** Today: this week at a glance, and up to two suggestions. */
export class InsightsCard {
  readonly el: HTMLElement;
  private title = h("span", { class: "card-title spacer" }, "This week");
  private facts = h("div", { class: "facts" });
  private tips = h("div", { class: "tips" });
  private tipList: Tip[] = [];
  private tipAt = 0;
  private last = 0;
  private sig = "";

  constructor() {
    this.el = h("section", { class: "card insights", style: "gap:8px" },
      h("div", { class: "row" }, this.title,
        h("button", { class: "btn quiet", on: { click: () => app.openAsk() } }, "Ask about your stats")),
      this.facts, this.tips);
    app.onData(() => this.refresh(true));
  }

  /** Cheap to call often: fetches at most once a minute unless `force`. */
  async refresh(force = false) {
    if (!force && Date.now() - this.last < 60_000) return;
    this.last = Date.now();
    let ins: Insights;
    try {
      ins = await api.insights();
    } catch (e) {
      return console.error(e);
    }
    const sig = JSON.stringify(ins);
    if (sig === this.sig) return;
    this.sig = sig;
    this.title.textContent = ins.summary.title;
    clear(this.facts, ...ins.summary.facts.map((f) =>
      h(f.day ? "button" : "div", { class: `fact${f.day ? " link" : ""}`, title: f.day ? "Open this day" : undefined,
          on: f.day ? { click: () => app.showDay(f.day!) } : undefined },
        h("span", { class: "tiny ellipsis" }, f.label),
        h("span", { class: "num-sm ellipsis" }, f.value),
        h("span", { class: "sub clamp2" }, f.note))));
    this.tipList = ins.tips;
    this.tipAt = Math.min(this.tipAt, Math.max(0, ins.tips.length - 1));
    this.showTip();
  }

  /** One suggestion at a time, with "1 of 2 ›" when there are more. */
  private showTip() {
    const t = this.tipList[this.tipAt];
    clear(this.tips, t ? this.tip(t) : h("div", { class: "tip-empty" },
      h("span", { class: "tip-icon quiet" }, icon("bulb")),
      h("div", { class: "tip-body" },
        h("div", { class: "body-strong" }, "No suggestions right now"),
        h("div", { class: "sub" }, "When a pattern shows up — a break you keep skipping, or long stretches without one — you'll see a suggestion here."))));
  }

  private tip(t: Tip) {
    const actions = t.actions.map((a, i) =>
      h("button", { class: i === 0 ? "btn soft sm" : "btn quiet sm", on: { click: () => runAction(a) } }, a.label));
    const later = h("button", { class: "btn quiet sm", title: "Hide this for two weeks", on: { click: async () => {
      try {
        app.setConfig(await api.dismiss_tip(t.id));
        toast("Hidden for two weeks");
      } catch (e) { errorToast(e); }
    } } }, "Not now");
    return h("div", { class: "tipcard" },
      h("span", { class: "tip-icon" }, icon("bulb")),
      h("div", { class: "tip-body" },
        h("div", { class: "body-strong" }, t.text),
        h("div", { class: "sub" }, t.detail),
        h("div", { class: "tip-actions" }, ...actions, later,
          this.tipList.length > 1 ? h("button", { class: "btn quiet sm tip-next", title: "Next suggestion", on: { click: () => {
            this.tipAt = (this.tipAt + 1) % this.tipList.length;
            this.showTip();
          } } }, `${this.tipAt + 1} of ${this.tipList.length}`, icon("next")) : null)));
  }
}

async function runAction(a: TipAction) {
  const b = { start: a.start, end: a.end };
  if (a.kind === "add") {
    await app.saveBreak(a.start, a.end); // says "Saved: …" itself
  } else if (a.kind === "remove") {
    await app.removeBreak(b);
  } else {
    app.openBreakEditor(a.start ? b : undefined);
  }
}

/** Stats: ready-made questions, answered from your own data (in a small sheet). */
export class AskCard {
  readonly el: HTMLElement;
  private chips = h("div", { class: "chips" });

  constructor(private openDay: (day: string) => void) {
    this.el = h("section", { class: "card ask", style: "gap:10px" },
      h("div", { class: "card-title", title: "Answered from your own data, on this computer. Nothing is sent anywhere." }, "Ask about your stats"),
      this.chips);
    api.questions().then((qs) => clear(this.chips, ...qs.map((q) =>
      h("button", { class: "chip", title: q.text, on: { click: () => this.ask(q) } }, q.label)))).catch(console.error);
  }

  private async ask(q: Question) {
    let a: Answer;
    try {
      a = await api.ask(q.id);
    } catch (e) {
      return errorToast(e);
    }
    const s = sheet();
    const parts: (HTMLElement | null)[] = [
      h("div", { class: "tiny" }, q.text),
      h("h2", { class: "dialog-title answer-headline" }, a.headline),
      a.lines.length ? h("ul", { class: "answer-lines" }, ...a.lines.map((l) => h("li", { class: "sub" }, l))) : null,
      h("div", { class: "row", style: "gap:8px" },
        a.day ? h("button", { class: "btn primary", style: "flex:1", on: { click: () => { s.close(); this.openDay(a.day!); } } }, "Show that day") : null,
        h("button", { class: a.day ? "btn soft" : "btn soft grow", on: { click: s.close } }, "Close")),
      h("div", { class: "tiny" }, "Calculated from your own data, on this computer."),
    ];
    s.body.append(...parts.filter((p): p is HTMLElement => p !== null));
  }
}
