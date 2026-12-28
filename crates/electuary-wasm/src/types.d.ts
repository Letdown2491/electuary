
/** Which Scruple network a wallet is for. */
export type Network = "mainnet" | "testnet" | "devnet";

/**
 * One Electuary server: an `HttpServer`, or your own object to use a proxy or another transport.
 *
 * A sync makes up to 8 requests at once. When a server answers 429 or 503 with `Retry-After`,
 * pause every request to it for that long, then try again. To report that the server answered
 * and said no (a 4xx other than 429), throw an error with `refused: true`.
 *
 * Each call gets an `AbortSignal` that fires if the library stops waiting for it, for example
 * because a sync was aborted. Pass it to `fetch`, so the request is dropped too.
 */
export interface Server {
  /** The server's name for messages, such as its URL. */
  label(): string;
  /** `GET` a path such as `/v1/status`, and give the body of a successful answer. */
  get(path: string, signal?: AbortSignal): Promise<Uint8Array>;
  /** `POST` a binary body to a path, and give the body of a successful answer. */
  post(path: string, body: Uint8Array, signal?: AbortSignal): Promise<Uint8Array>;
}

/** What the library throws. The message is written for the user, and never holds the phrase. */
export interface WalletError extends Error {
  name: "WalletError";
  /**
   * - `badPhrase`: the recovery phrase or device code isn't valid.
   * - `wrongPhrase`: it's valid, but belongs to a different wallet.
   * - `locked`: this needs the wallet's keys; call `unlock`.
   * - `busy`: a sync or another call is changing the wallet. Wait for it.
   * - `refused`: every server refused the transaction, so it wasn't sent.
   * - `unsure`: no server confirmed it got the transaction, but one may have. Don't make a new
   *   payment in its place: sync to find out, or `resubmit`.
   * - `failed`: anything else.
   */
  kind: "badPhrase" | "wrongPhrase" | "locked" | "busy" | "refused" | "unsure" | "failed";
}

/** How far a sync, or making a vault's keys, has got. */
export type Progress =
  | { kind: "servers" }
  | { kind: "headers"; done: number; total: number }
  | { kind: "keys"; done: number; total: number }
  | { kind: "blocks"; done: number; total: number }
  | { kind: "mempool" };

/** For `Wallet.sync`. */
export interface SyncOptions {
  /** Called as the sync moves on. Return quickly, and don't call the wallet from it. */
  onProgress?: (progress: Progress) => void;
  /** Abort it to stop the sync. Its work so far is kept. */
  signal?: AbortSignal;
}

/** Which balance to look at. Leave it out for the wallet's own. */
export type Account = { kind: "main" } | { kind: "vault"; id: string };

/** How much to pay: grains with the fee on top, or everything spendable less the fee. */
export type SendAmount = { kind: "exact"; grains: number } | { kind: "all" };

/** An address that has been read and checked. */
export interface AddressInfo {
  address: string;
  /** Whether it belongs to a vault, rather than a single key. */
  vault: boolean;
}

/** Going rates for fees, in grains a byte. */
export interface FeeRates {
  minimum: number;
  normal: number;
  priority: number;
}

/** A balance, in grains. One XSL is 100,000,000 grains. */
export interface Balance {
  /** Confirmed and spendable. */
  spendable: number;
  /** Mined but not yet mature. */
  immature: number;
  /** Unconfirmed payments coming in, including change from the wallet's own. */
  incoming: number;
  /** Confirmed coins that unconfirmed payments spend. */
  outgoing: number;
}

/** One recipient of a payment. */
export interface PaidTo {
  address: string;
  /** In grains. */
  amount: number;
}

/** One line of history. */
export interface HistoryEntry {
  txid: string;
  /** The block it's in, or null until it confirms. */
  height: number | null;
  /** When that block was mined, in seconds since 1970, or null. */
  time: number | null;
  /** Change in the balance, in grains. Negative for payments out, fee included. */
  net: number;
  /** The fee in grains, if this account paid all of it. */
  fee: number | null;
  /** For a payment out, everyone else it paid. For a payment in, the account's own addresses. */
  paid: PaidTo[];
  /** Whether it's a mining reward. */
  coinbase: boolean;
}

/** An unspent coin. */
export interface Coin {
  /** Where it is on the chain, as `height:transaction:output`. */
  id: string;
  amount: number;
  coinbase: boolean;
}

/** What a sync did. */
export interface SyncReport {
  tipHeight: number;
  /** Blocks replaced by a reorg. */
  reorgedBlocks: number;
  /** Confirmed transactions the wallet didn't know. */
  newTxs: number;
  /** Unconfirmed transactions involving the wallet. */
  unconfirmedTxs: number;
  /** The wallet was locked and may miss payments to unused addresses until unlocked and synced. */
  needsUnlock: boolean;
  /** Servers that agreed with each other. With fewer than two, suggest adding another. */
  agreed: string[];
  /** Things the user should hear about, such as servers that disagree or a double-spend. */
  warnings: string[];
}

/** What `checkServer` found. */
export interface ServerCheck {
  tipHeight: number;
  /** Whether it agrees with the wallet about the chain, or null with nothing to compare yet. */
  agrees: boolean | null;
}

/**
 * What to do about a message from the live stream. For `sync`, wait `afterMs` first: the delay
 * hides which message prompted the sync. If a sync is already due, that one is enough.
 */
export type StreamAction =
  | { kind: "nothing" }
  | { kind: "changed" }
  | { kind: "sync"; afterMs: number }
  | { kind: "warn"; text: string };

/** What a payment does, to show before it's sent. */
export interface PaymentDetails {
  txid: string;
  address: string;
  amount: number;
  fee: number;
  change: number;
  /** In bytes. */
  size: number;
}

/** What raising a fee does, to show before it's sent. */
export interface FeeBumpDetails {
  /** The new transaction's id. */
  txid: string;
  /** The id of the one it replaces. */
  replaces: string;
  oldFee: number;
  fee: number;
  /** Extra coins it spends to cover the fee. With none, the fee comes out of the change. */
  addedCoins: number;
}

/** A transaction that at least one server accepted. */
export interface Sent {
  txid: string;
  acceptedBy: string[];
  /** What went wrong with the other servers. */
  warnings: string[];
}

/** A vault in the wallet. */
export interface VaultInfo {
  id: string;
  name: string;
  /** Signatures a payment needs. */
  threshold: number;
  /** The cosigners' names. */
  cosigners: string[];
  /** This wallet's name among them, or null if it can only watch. */
  me: string | null;
  /** Every cosigner should see the same code. Ask the user to compare before paying in. */
  securityCode: string;
}

/** An invite to a vault, to show before joining. */
export interface InviteDetails {
  name: string;
  /** Who made the invite. */
  from: string;
  threshold: number;
  cosigners: number;
  addresses: number;
  /** Whether this wallet has joined already. */
  joined: boolean;
  /** Another of this wallet's vaults uses the same keys, so payments could be linked. Warn. */
  sharesKeys: boolean;
}

/** A vault that isn't finished yet. */
export interface VaultSetup {
  id: string;
  name: string;
  threshold: number;
  cosigners: number;
  /** Whether this wallet is the one making it. */
  mine: boolean;
  /** The cosigners who have joined, as far as this wallet knows. */
  joined: string[];
  /** What to send: the invite for the other cosigners, or this wallet's reply to one. */
  message: string;
}

/** What adding a cosigner's reply did. When `done`, send `message` to every cosigner. */
export type ReplyAdded =
  | { kind: "waiting"; setup: VaultSetup }
  | { kind: "done"; vault: VaultInfo; message: string };

/** What a vault payment does. Show it, warnings included, before the user signs or sends. */
export interface VaultPayment {
  txid: string;
  vaultId: string;
  paid: PaidTo[];
  /** What goes back to the vault, in grains. */
  change: number;
  fee: number;
  size: number;
  /** The cosigners who have signed. */
  signedBy: string[];
  threshold: number;
  /** Whether it has every signature it needs, and can be sent. */
  ready: boolean;
  warnings: string[];
  /** The payment as text, to pass to the other cosigners. */
  message: string;
}
