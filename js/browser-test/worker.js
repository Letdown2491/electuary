// The library in a worker, as the guide recommends for web apps.
import init, { newPhrase, Wallet, encryptPhrase, decryptPhrase } from "../pkg/electuary.js";

await init();
const phrase = newPhrase();
const wallet = Wallet.create(phrase, "devnet");
const back = decryptPhrase(encryptPhrase(phrase, "pw"), "pw");
postMessage({ address: wallet.receiveAddress(), same: back.join() === phrase.join() });
