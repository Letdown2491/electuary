// Compiled with tsc --noEmit, never run: it checks that the types allow what the guide shows, and
// that the hand-written ones match what the library returns.
import init, {
  Wallet, HttpServer, newPhrase, checkAddress, feeRates, encryptPhrase, decryptPhrase, smallestPayment, deviceCodeNumber,
  type Server, type SyncReport, type Progress, type WalletError, type HistoryEntry,
} from "electuary";

export async function example(saved: Uint8Array | null, password: string): Promise<void> {
  await init();
  const servers: Server[] = [
    new HttpServer("https://node1.electuary.xyz"),
    new HttpServer("https://electuary.ruxit.tech"),
  ];
  const phrase = newPhrase();
  const sealed: string = encryptPhrase(phrase, password);
  const wallet = saved ? Wallet.open(decryptPhrase(sealed, password), saved) : Wallet.create(phrase, "mainnet");
  phrase.fill(0);
  const device: number = deviceCodeNumber(new TextEncoder().encode("xslsubA..."));
  console.log(device);
  const locked = Wallet.openLocked(wallet.save());

  // Options and accounts can be left out.
  const report: SyncReport = await wallet.sync(servers);
  const stop = new AbortController();
  await locked.sync(servers, { signal: stop.signal, onProgress: (p: Progress) => void p.kind });
  console.log(report.agreed.length, report.tipHeight);

  const { spendable, incoming } = wallet.balance();
  const history: HistoryEntry[] = wallet.history();
  const address: string = wallet.receiveAddress();
  const vault: string = wallet.receiveAddress({ kind: "main" });
  console.log(spendable + incoming, history.length, address, vault, checkAddress(address, "mainnet").vault);

  const rates = await feeRates(servers);
  const grains = 100_000_000;
  if (grains < smallestPayment()) return;
  const payment = wallet.preparePayment(address, { kind: "exact", grains }, rates.normal);
  const details = payment.details();
  console.log(details.fee, details.amount);
  try {
    const sent = await wallet.submit(servers, payment);
    console.log(sent.txid);
  } catch (e) {
    const kind: WalletError["kind"] = (e as WalletError).kind;
    if (kind === "unsure") console.log("maybe sent");
  }
  await new HttpServer("http://127.0.0.1:8080", true).get("/v1/status", stop.signal);
  wallet.createVault("Savings", 2, 3, "me", 20);
  wallet.free();
}
