// Pure state model for the chat thread. The Chat component holds an `Item[]`
// and applies these transforms as the agent streams; keeping them here (free of
// React) makes the streaming behavior easy to read, reuse, and unit-test.

import type { ChatMessage, MessageContent, ModelErrorDetail, StageRun } from "../../lib/types";
import { isMediaPath } from "../../lib/attachments";

const MAX_THREAD_ITEMS = 300;
const MAX_TOOL_RESULT_CHARS = 4000;
const MAX_TOOL_ARGS_CHARS = 16_000;
const MAX_CANVAS_ARGS_CHARS = 128_000;

function displayText(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, max)}\n… [full value remains in history]` : text;
}

const displayArgs = (name: string, args: string) =>
  displayText(args, name === "canvas" ? MAX_CANVAS_ARGS_CHARS : MAX_TOOL_ARGS_CHARS);

export function capThread(items: Item[]): Item[] {
  if (items.length <= MAX_THREAD_ITEMS) return items;
  return [
    { id: uid(), kind: "notice", text: "Older messages were released from memory; open the inspector to view them." },
    ...items.slice(-(MAX_THREAD_ITEMS - 1)),
  ];
}

/** The displayable text of a message's content. A plain string passes through;
 *  a multimodal Parts array (from an attachment message) contributes only its
 *  text parts — without this, an array would render as "[object Object]". */
function contentText(content: MessageContent | null | undefined): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    // ContentPart is a discriminated union; narrow to text parts in the closure
    // so we only read `.text` where it exists.
    return content.flatMap((p) => (p.type === "text" ? [p.text] : [])).join("");
  }
  return "";
}

/** Mirror of the chip line the host appends to a prompt with media
 *  (`run_turn`): `\n\nAttached: [Image #1] a.png, [Video #1] b.mp4`. The
 *  model reads it; the bubble showed the prompt as typed. */
const ATTACHED_LINE = /\n\nAttached: \[(?:Image|Video|Audio) #\d+\][^\n]*$/;

/** Mirror of the note standing in for a video or audio attachment
 *  (`Attachment::media_note`), capturing where the file was saved. */
const SAVED_MEDIA_NOTE = /^\[Attached (?:video|audio) `[^`]*` \([^)]*\), saved at `([^`]+)`/;

/** A stored user message as the bubble showed it when it was sent: the prompt
 *  as typed, and its media (images, plus video/audio the notes say were saved)
 *  in attachment order. The other text parts are notes and documents the
 *  attachments became for the model. */
export function userMessage(content: MessageContent | null | undefined): {
  text: string;
  media: string[];
} {
  if (!Array.isArray(content)) return { text: contentText(content).replace(ATTACHED_LINE, ""), media: [] };
  let text = "";
  const media: string[] = [];
  content.forEach((p, i) => {
    if (p.type === "image_url") media.push(p.image_url.url);
    if (p.type !== "text") return;
    const saved = SAVED_MEDIA_NOTE.exec(p.text);
    if (saved) media.push(saved[1]);
    // The prompt leads; with no prompt typed, the first part is already a note.
    else if (i === 0 && !p.text.startsWith("[Attached ")) text = p.text.replace(ATTACHED_LINE, "");
  });
  return { text, media };
}

export type Item =
  | { id: string; kind: "user"; text: string; images?: string[] }
  | {
      id: string;
      kind: "assistant";
      text: string;
      streaming: boolean;
      error?: boolean;
      /** The bubble was opened mid-reply (see `resumeMidTurn`): its text is
       *  only the tail streamed since, so the turn's returned `final` — the
       *  whole reply — wins when the bubble settles. */
      partial?: boolean;
    }
  // A quiet system line (a refused command). A model-call
  // failure carries its structured `error` so the line can open a detail view.
  | { id: string; kind: "notice"; text: string; error?: ModelErrorDetail; memories?: string[] }
  // Which model did the work below it, for a chat on a combo: drawn where the
  // stage or the model changes. A review's finder and verifier share one mark.
  | { id: string; kind: "stage"; steps: StageStep[]; reason?: string }
  // An inline API-key entry card, shown in place of a reply when a turn failed
  // authentication (a 401). It carries the failed prompt so the turn can be
  // retried once a key is saved.
  | { id: string; kind: "apikey"; text: string; attachments: string[] }
  // An inline "continue this chat" card, shown where the reply would be when a
  // turn died recoverably (e.g. a 402 out-of-credits error) or when a resumed
  // transcript ends mid-turn. `message` explains why; `text`/`attachments`
  // carry the failed prompt so a retry can fall back to the API-key card if it
  // then hits a 401.
  // `lastError` is the last failed model call seen this turn (if the retries
  // ran out), so the card can open the same detail view as the notices.
  | {
      id: string;
      kind: "retry";
      text: string;
      attachments: string[];
      message: string;
      lastError?: ModelErrorDetail;
    }
  | {
      id: string;
      kind: "tool";
      name: string;
      /** The model's id for the call, when the event carried one. Calls in one
       *  reply may run concurrently, so the end is paired to its start by id. */
      callId?: string;
      /** Raw JSON arguments the model called the tool with. */
      args: string;
      /** The tool's output (filled in when it finishes). */
      result: string;
      running: boolean;
      startedAt: number;
      endedAt?: number;
    };

/** A combo stage and the model that ran it. No `stage` is a turn run off any
 *  combo, on the chat's single model. */
export interface StageStep {
  stage: string;
  model: string;
}

let counter = 0;
/** A stable, unique React key for a thread item. */
export const uid = () => `i${counter++}`;

/** Re-render a stored transcript into thread items. System prompts and raw tool
 *  results are omitted; an assistant's tool calls become finished tool chips. */
export function transcriptToItems(messages: ChatMessage[], stages: StageRun[] = []): Item[] {
  // Tool results arrive as separate `tool`-role messages keyed by call id; index
  // them first so each tool call can be shown with its output.
  const results = new Map<string, string>();
  for (const m of messages) {
    if (m.role === "tool" && m.tool_call_id) results.set(m.tool_call_id, contentText(m.content));
  }

  let items: Item[] = [];
  let run = 0;
  for (const [index, m] of messages.entries()) {
    for (; run < stages.length && stages[run].message < index; run++) items = markStage(items, stages[run]);
    if (m.role === "user") {
      const text = contentText(m.content);
      // The agent's own follow-up carrying a tool's image to the model (a
      // generation, a screenshot): the tool card already shows the picture,
      // so the synthetic bubble would only repeat it.
      if (isToolImageDelivery(text)) continue;
      // Plan mode's own messages are protocol, not something the user typed:
      // show what happened, not the instructions the model was handed.
      const plan = planMessage(text);
      if (plan) {
        items.push(
          plan.kind === "notice"
            ? { id: uid(), kind: "notice", text: plan.text }
            : { id: uid(), kind: "user", text: plan.text },
        );
        continue;
      }
      const { text: typed, media } = userMessage(m.content);
      if (typed || media.length)
        items.push({ id: uid(), kind: "user", text: typed, images: media.length ? media : undefined });
    } else if (m.role === "assistant") {
      const text = contentText(m.content);
      if (text) items.push({ id: uid(), kind: "assistant", text, streaming: false });
      for (const tc of m.tool_calls ?? []) {
        items.push({
          id: uid(),
          kind: "tool",
          name: tc.function?.name || "tool",
          args: displayArgs(tc.function?.name || "tool", tc.function?.arguments || ""),
          result: displayText((tc.id && results.get(tc.id)) || "", MAX_TOOL_RESULT_CHARS),
          running: false,
          startedAt: 0,
        });
      }
    }
  }
  for (; run < stages.length; run++) items = markStage(items, stages[run]);
  return capThread(items);
}

/** Mirror of the agent's synthetic tool-image message (`push_tool_images`). */
const TOOL_IMAGE_DELIVERY = "The image(s) produced by the tool call above:";

/** How a stored plan-mode message reads in the thread, or null for an
 *  ordinary one: turning plan mode on or off is a notice, and an approved
 *  plan is the user's own act (the model was sent the plan's full text). */
export function planMessage(text: string): { kind: "notice" | "user"; text: string } | null {
  const trimmed = text.trimStart();
  const approved = /^<approved-plan path="([^"]*)">/.exec(trimmed);
  if (approved) return { kind: "user", text: `Approved the plan in ${approved[1]}.` };
  if (!trimmed.startsWith("<plan-mode>")) return null;
  return {
    kind: "notice",
    text: /Plan mode is off/.test(trimmed)
      ? "Plan mode off: the tree is writable again"
      : "Plan mode on: the tree is read-only while a plan is written",
  };
}

/** Whether a stored user message is the agent handing a tool's image to
 *  the model rather than something the user wrote. */
export function isToolImageDelivery(text: string): boolean {
  return text.trim().startsWith(TOOL_IMAGE_DELIVERY);
}

/** The user's prompt (with any image attachments) plus an empty in-flight
 *  assistant bubble for its reply. */
export function startTurn(prev: Item[], prompt: string, attachments: string[] = []): Item[] {
  // Every media file the user attached rides the bubble (video and audio
  // render as players; the model itself only sees images).
  const images = attachments.filter(isMediaPath);
  return capThread([
    ...prev,
    { id: uid(), kind: "user", text: prompt, images: images.length ? images : undefined },
    { id: uid(), kind: "assistant", text: "", streaming: true },
  ]);
}

/** Append a streamed token to the in-flight assistant bubble (creating one if
 *  the previous bubble was retired by a tool call). */
export function appendToken(prev: Item[], token: string): Item[] {
  const next = [...prev];
  for (let i = next.length - 1; i >= 0; i--) {
    const it = next[i];
    if (it.kind === "assistant" && it.streaming) {
      next[i] = { ...it, text: it.text + token };
      return capThread(next);
    }
  }
  next.push({ id: uid(), kind: "assistant", text: token, streaming: true });
  return capThread(next);
}

/** An in-flight assistant bubble with no user bubble above it — for a turn
 *  the chat starts on its own (delivering a generation that finished while
 *  it was idle). */
export function openReply(prev: Item[]): Item[] {
  return capThread([...prev, { id: uid(), kind: "assistant", text: "", streaming: true }]);
}

/** Rejoin a chat that is mid-reply after its live thread was released from
 *  the cache (a background run evicted under the running-session cap): the
 *  persisted transcript renders as usual, then an in-flight bubble opens so
 *  the tokens still arriving land somewhere and the activity indicator shows.
 *  Whatever streamed before the rejoin is gone from memory — the bubble is
 *  marked `partial` so the turn's final text replaces it in full. */
export function resumeMidTurn(prev: Item[]): Item[] {
  return capThread([...prev, { id: uid(), kind: "assistant", text: "", streaming: true, partial: true }]);
}

/** Begin a tool chip with the call's arguments. Retire an empty "thinking"
 *  bubble it supersedes, or finalize a non-empty preamble bubble (e.g. "I'll
 *  build that…") so its activity indicator hands off to the tool chip. */
export function toolStart(
  prev: Item[],
  name: string,
  args: string,
  startedAt: number,
  callId?: string,
): Item[] {
  let next = [...prev];
  const last = next[next.length - 1];
  if (last && last.kind === "assistant" && last.streaming) {
    if (last.text === "") {
      next = next.slice(0, -1);
    } else {
      next[next.length - 1] = { ...last, streaming: false };
    }
  }
  next.push({
    id: uid(),
    kind: "tool",
    name,
    callId,
    args: displayArgs(name, args),
    result: "",
    running: true,
    startedAt,
  });
  return capThread(next);
}

/** The most live output a running chip accumulates before the head is dropped. */
const MAX_LIVE_OUTPUT_CHARS = 8_000;

/** Append a chunk of live output to the running chip it belongs to (by call
 *  id, else the newest running chip of that name). The end event replaces
 *  this with the real result. */
export function toolProgress(prev: Item[], name: string, chunk: string, callId?: string): Item[] {
  // The host coalesces a call's output into one event per flush, so this runs
  // a few times a second at most; still, find the chip before copying so an
  // unmatched chunk (a chip already sealed) costs no allocation at all.
  for (let i = prev.length - 1; i >= 0; i--) {
    const it = prev[i];
    if (it.kind !== "tool" || !it.running) continue;
    const matches = callId && it.callId ? it.callId === callId : it.name === name;
    if (!matches) continue;
    const combined = it.result + chunk;
    const next = prev.slice();
    next[i] = { ...it, result: combined.slice(Math.max(0, combined.length - MAX_LIVE_OUTPUT_CHARS)) };
    return next;
  }
  return prev;
}

/** Finish the matching running tool chip (recording its result) and open a
 *  fresh bubble for any text the model emits next. The match is by call id
 *  when the event carries one (concurrent calls of the same tool end in any
 *  order), else the most recent running chip of that name. */
export function toolEnd(
  prev: Item[],
  name: string,
  result: string,
  endedAt: number,
  callId?: string,
): Item[] {
  const next = [...prev];
  for (let i = next.length - 1; i >= 0; i--) {
    const it = next[i];
    if (it.kind !== "tool" || !it.running) continue;
    const matches = callId && it.callId ? it.callId === callId : it.name === name;
    if (matches) {
      next[i] = { ...it, running: false, result: displayText(result || it.result, MAX_TOOL_RESULT_CHARS), endedAt };
      break;
    }
  }
  // One fresh bubble is enough while several calls are finishing.
  const last = next[next.length - 1];
  if (!(last && last.kind === "assistant" && last.streaming && last.text === "")) {
    next.push({ id: uid(), kind: "assistant", text: "", streaming: true });
  }
  return capThread(next);
}

/** Settle the in-flight assistant bubble: keep streamed text, fall back to the
 *  returned `final`, and drop the bubble if it ended up empty. */
export function finalizeAssistant(prev: Item[], final: string, error = false): Item[] {
  const next = [...prev];
  for (let i = next.length - 1; i >= 0; i--) {
    const it = next[i];
    if (it.kind === "assistant" && it.streaming) {
      // A bubble opened mid-reply holds only a tail of the text; the returned
      // final is the whole reply, so it takes precedence there.
      const text = (it.partial ? final || it.text : it.text || final) || "";
      if (text === "") next.splice(i, 1);
      else next[i] = { ...it, text, streaming: false, error, partial: undefined };
      return capThread(next);
    }
  }
  if (final) next.push({ id: uid(), kind: "assistant", text: final, streaming: false, error });
  return capThread(next);
}

/** Replace the in-flight assistant bubble with an inline API-key prompt after a
 *  turn failed authentication. Drops the empty streaming bubble (or settles a
 *  non-empty one), then appends a card carrying the failed turn so it can be
 *  retried in place once a key is entered. */
export function appendApiKeyPrompt(prev: Item[], text: string, attachments: string[]): Item[] {
  const next = [...prev];
  for (let i = next.length - 1; i >= 0; i--) {
    const it = next[i];
    if (it.kind === "assistant" && it.streaming) {
      if (it.text === "") next.splice(i, 1);
      else next[i] = { ...it, streaming: false };
      break;
    }
  }
  next.push({ id: uid(), kind: "apikey", text, attachments });
  return capThread(next);
}

/** Retire an inline recovery card (API-key prompt or retry card) once its
 *  action fired, and open a fresh streaming assistant bubble to receive the
 *  retried turn's reply. */
export function resolveRecoveryPrompt(prev: Item[], id: string): Item[] {
  const next = prev.filter((it) => it.id !== id);
  next.push({ id: uid(), kind: "assistant", text: "", streaming: true });
  return capThread(next);
}

/** Replace the in-flight assistant bubble with an inline retry card after a
 *  turn died recoverably (e.g. out of credits). Same shape as
 *  [`appendApiKeyPrompt`]: settle/drop the streaming bubble, then append a card
 *  carrying the failed turn so it can be continued in place. */
export function appendRetryPrompt(
  prev: Item[],
  text: string,
  attachments: string[],
  message: string,
): Item[] {
  const next = [...prev];
  for (let i = next.length - 1; i >= 0; i--) {
    const it = next[i];
    if (it.kind === "assistant" && it.streaming) {
      if (it.text === "") next.splice(i, 1);
      else next[i] = { ...it, streaming: false };
      break;
    }
  }
  const lastError = lastModelError(prev);
  next.push(
    lastError
      ? { id: uid(), kind: "retry", text, attachments, message, lastError }
      : { id: uid(), kind: "retry", text, attachments, message },
  );
  return capThread(next);
}

/** The most recent failed model call in the turn that is ending — the last
 *  retry notice after the last user message. A failure card built from it can
 *  show the provider's actual response, which the turn's final error string
 *  (a summary of the attempts) no longer carries. */
export function lastModelError(items: Item[]): ModelErrorDetail | undefined {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.kind === "user") return undefined;
    if (it.kind === "notice" && it.error) return it.error;
  }
  return undefined;
}

/** Drop any pending retry cards — a fresh prompt supersedes them (the dangling
 *  user turn is still in the transcript, so the model answers both), and a
 *  stale card left behind would re-drive an already-settled transcript. */
export function dropRetryPrompts(prev: Item[]): Item[] {
  return capThread(prev.some((it) => it.kind === "retry") ? prev.filter((it) => it.kind !== "retry") : prev);
}

/** Whether a stored transcript stops mid-turn — it ends on a user message (the
 *  reply never arrived: an API error, out of credits, or the app closed) or on
 *  a tool result the model never got to react to. Such a chat can be continued
 *  in place by re-driving the transcript. */
export function endsMidTurn(messages: ChatMessage[]): boolean {
  const last = messages[messages.length - 1];
  return last !== undefined && (last.role === "user" || last.role === "tool");
}

/** The text of the transcript's last user message (for a retry card's carried
 *  prompt). Empty if there is none. */
export function lastUserText(messages: ChatMessage[]): string {
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i].role === "user") return userMessage(messages[i].content).text;
  }
  return "";
}

/** Add a centered notice line (e.g. a refused command). Inserts it
 *  before a trailing empty in-flight assistant bubble so the continued reply
 *  still streams below it. */
export function appendNotice(prev: Item[], text: string, error?: ModelErrorDetail, memories?: string[]): Item[] {
  return insertBeforeReply(prev, {
    id: uid(),
    kind: "notice",
    text,
    ...(error && { error }),
    ...(memories && { memories }),
  });
}

/** Add a line to the thread, above the reply still to come. */
function insertBeforeReply(prev: Item[], line: Item): Item[] {
  const last = prev[prev.length - 1];
  if (last && last.kind === "assistant" && last.streaming) {
    if (last.text === "") return capThread([...prev.slice(0, -1), line, last]);
    // Text after the notice is a new round (a nudged re-call): it gets its own
    // bubble below the notice rather than running on into this one.
    return capThread([...prev.slice(0, -1), { ...last, streaming: false }, line]);
  }
  return capThread([...prev, line]);
}

type StageItem = Extract<Item, { kind: "stage" }>;

const isReviewStep = ({ stage }: StageStep) => stage === "review" || stage === "verify";
const isReviewMark = (it: Item | undefined): it is StageItem =>
  it?.kind === "stage" && it.steps.every(isReviewStep);

/** The stage and model the end of the thread was run on, if any is marked. */
function currentStep(items: Item[]): StageStep | undefined {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.kind === "stage") return it.steps[it.steps.length - 1];
  }
  return undefined;
}

/** Mark that the work from here on is `step`'s. A thread already on that
 *  stage and model is left as it is, and so is one that never ran a combo
 *  when a turn runs off any. */
export function markStage(prev: Item[], { stage, model }: StageStep, reason?: string): Item[] {
  const step = { stage, model };
  const same = (s: StageStep) => s.stage === stage && s.model === model;
  const last = prev[prev.length - 1];
  if (isReviewStep(step) && isReviewMark(last)) {
    if (last.steps.some(same)) return prev;
    return [...prev.slice(0, -1), { ...last, steps: [...last.steps, step] }];
  }
  const current = currentStep(prev);
  if (current ? same(current) : !stage) return prev;
  return insertBeforeReply(prev, { id: uid(), kind: "stage", steps: [step], ...(reason && { reason }) });
}

/** Show a finished review as the transcript stores it: its request, the
 *  models that did it, and its report. The mark was drawn while it ran, before
 *  there was a request to put it under. */
export function settleReview(prev: Item[], request: string, report: string): Item[] {
  const mark = prev[prev.length - 1];
  const marked = isReviewMark(mark);
  const asked = startTurn(marked ? prev.slice(0, -1) : prev, request);
  return finalizeAssistant(marked ? insertBeforeReply(asked, mark) : asked, report);
}
