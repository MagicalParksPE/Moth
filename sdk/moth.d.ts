// Ambient type declarations for the Moth plugin API.
//
// Plugins are TypeScript, bundled to JavaScript, and run in QuickJS. The host
// exposes a single global `moth`, scoped by capability: a namespace is only
// usable if the plugin's manifest grants the matching capability (noted on each
// below). Mirrors the Rust `moth-api` surface; the two are kept in step.

/** Capability ids a plugin may request in its manifest `grants`. */
export type Capability =
  | "gateway"
  | "stores"
  | "rewrite"
  | "messages"
  | "discord-read"
  | "discord-write"
  | "http"
  | "ui"
  | "storage"
  | "commands"
  | "appearance";

/** Verdict a hook returns for a mutable item. Return nothing to keep it. */
export type Verdict = void | { replace: string } | { drop: true };

export interface InboundMessage {
  readonly id: string;
  readonly channelId: string;
  readonly authorId: string;
  readonly content: string;
}

export interface OutgoingMessage {
  readonly channelId: string;
  content: string;
}

export interface GatewayPayload {
  /** Dispatch event name, e.g. "MESSAGE_CREATE". */
  readonly event: string;
  readonly channelId?: string;
  readonly guildId?: string;
  readonly authorId?: string;
  /** Parsed JSON payload. */
  json(): unknown;
}

export interface GatewayFilter {
  channelId?: string;
  guildId?: string;
  authorId?: string;
}

/** Always available. */
export interface LogApi {
  info(msg: string): void;
  warn(msg: string): void;
  error(msg: string): void;
}

/** Always available. Per-plugin key/value storage. */
export interface StorageApi {
  get<T = unknown>(key: string): T | undefined;
  set(key: string, value: unknown): void;
  remove(key: string): void;
}

/** Always available. Typed settings backing the plugin's settings page. */
export interface SettingsApi {
  get<T = unknown>(key: string): T | undefined;
  set(key: string, value: unknown): void;
}

/** Requires `ui`. */
export interface UiApi {
  /** Mount a node into a named host slot (e.g. "ComposerActions"). */
  mount(slot: string, node: UiNode): Disposable;
  toast(text: string): void;
}

export type UiNode =
  | { kind: "button"; label: string; onPress(): void }
  | { kind: "text"; text: string };

export interface Disposable {
  dispose(): void;
}

/** Requires `commands`. */
export interface CommandsApi {
  register(name: string, handler: (args: string) => void): Disposable;
}

/** Requires `appearance`. */
export interface AppearanceApi {
  setColors(colors: Record<string, string>): void;
}

/** Requires `gateway`. Handlers run after Discord handles the event. */
export interface GatewayApi {
  subscribe(
    event: string,
    handler: (payload: GatewayPayload) => void,
    filter?: GatewayFilter,
  ): Disposable;
}

/** Requires `http`. Outbound requests to non-Discord hosts. */
export interface HttpApi {
  fetch(url: string, init?: { method?: string; body?: string }): Promise<{
    status: number;
    text(): Promise<string>;
  }>;
}

/** Requires `discord-read` / `discord-write`. Uses your authed session. */
export interface DiscordApi {
  get<T = unknown>(route: string): Promise<T>;
  /** Requires `discord-write`. */
  post<T = unknown>(route: string, body: unknown): Promise<T>;
}

export interface Moth {
  readonly log: LogApi;
  readonly storage: StorageApi;
  readonly settings: SettingsApi;
  readonly ui: UiApi;
  readonly commands: CommandsApi;
  readonly appearance: AppearanceApi;
  readonly gateway: GatewayApi;
  readonly http: HttpApi;
  readonly discord: DiscordApi;
}

declare global {
  /** The Moth host API. Capability-scoped; see each namespace. */
  const moth: Moth;
}

export {};
