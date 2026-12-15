// The popup only shows what the background script tells it, and asks it to act.
const api = globalThis.browser ?? globalThis.chrome;
const GRAINS = 100_000_000;
const $ = (id) => document.getElementById(id);

// While this port is open the background keeps the wallet unlocked. Closing the popup locks it.
api.runtime.connect({ name: "popup" });

const xsl = (grains) => `${(grains / GRAINS).toLocaleString(undefined, { maximumFractionDigits: 8 })} XSL`;

// Answers can arrive out of order, so only the newest one is shown.
let asked = 0;
let polling = null;

async function call(action, details) {
  const mine = ++asked;
  const answer = await api.runtime.sendMessage({ action, ...details });
  if (mine === asked) show(answer.state);
  return answer;
}

// Refresh what's shown, leaving any error on screen.
const refresh = () => call("state").catch(() => {});

// Do what the user asked, and show whether it worked.
async function ask(action, details = {}) {
  const answer = await call(action, details);
  $("error").hidden = answer.ok;
  if (!answer.ok) {
    $("error").textContent = answer.kind === "locked" ? "Unlock the wallet first." : answer.error;
    throw new Error(answer.error);
  }
  return answer.value;
}

// Buttons wait for their answer, and errors are already on screen.
function button(id, f) {
  $(id).addEventListener("click", async () => {
    $(id).disabled = true;
    try {
      await f();
    } catch {
      // Shown by ask().
    } finally {
      $(id).disabled = false;
    }
  });
}

function show(state) {
  // While a sync runs, look again every second, in case a message about it went astray.
  if (state.syncing && !polling) polling = setInterval(refresh, 1_000);
  if (!state.syncing && polling) polling = clearInterval(polling) ?? null;
  $("network").textContent = state.network;
  const backingUp = !$("backup").hidden;
  $("setup").hidden = state.hasWallet;
  $("main").hidden = !state.hasWallet || backingUp;
  if (!state.hasWallet) return;

  const b = state.balance;
  $("spendable").textContent = xsl(b.spendable);
  const other = [];
  if (b.incoming) other.push(`${xsl(b.incoming)} on its way in`);
  if (b.outgoing) other.push(`${xsl(b.outgoing)} on its way out`);
  if (b.immature) other.push(`${xsl(b.immature)} still maturing`);
  $("other").textContent = other.join(", ");

  let status;
  if (state.syncing) {
    const p = state.progress;
    const steps = { headers: "Checking headers", keys: "Making keys", blocks: "Searching blocks" };
    status = steps[p?.kind] ? `${steps[p.kind]}: ${p.done} of ${p.total}` : "Syncing…";
  } else if (state.tip === null) {
    status = "Not synced yet.";
  } else {
    const agreed = state.agreed ? `, ${state.agreed.length} of ${state.servers.length} servers agreed` : "";
    status = `Up to block ${state.tip}${agreed}.`;
  }
  if (state.problem) status += ` ${state.problem}`;
  $("status").textContent = status;
  $("address").textContent = state.address;

  $("locked-send").hidden = !state.locked;
  $("send-form").hidden = state.locked || !!state.payment;
  $("confirm").hidden = !state.payment;
  if (state.payment) {
    const p = state.payment;
    $("confirm-text").textContent = `Send ${xsl(p.amount)} to ${p.address}, with a fee of ${xsl(p.fee)}?`;
  }

  $("history").replaceChildren(...state.history.map((entry) => {
    const li = document.createElement("li");
    const what = document.createElement("span");
    what.textContent = entry.height === null ? "On its way" : `Block ${entry.height}`;
    const amount = document.createElement("span");
    amount.textContent = (entry.net > 0 ? "+" : "") + xsl(entry.net);
    amount.className = entry.net > 0 ? "in" : "out";
    li.append(what, amount);
    return li;
  }));
  $("history").classList.toggle("empty", !state.history.length);
  if (!state.history.length) $("history").textContent = "Nothing yet.";
}

// Setting up.
const defaultServers = {
  mainnet: "https://node1.electuary.xyz\nhttps://electuary.ruxit.tech",
  devnet: "http://127.0.0.1:8750",
};
$("servers").value = defaultServers.mainnet;
$("network-choice").addEventListener("change", () => {
  $("servers").value = defaultServers[$("network-choice").value];
});
for (const radio of document.querySelectorAll('input[name="mode"]')) {
  radio.addEventListener("change", () => {
    const restore = radio.value === "restore" && radio.checked;
    $("restore-fields").hidden = !restore;
    $("set-up").textContent = restore ? "Restore wallet" : "Make wallet";
  });
}
button("set-up", async () => {
  const restore = $("restore-fields").hidden === false;
  const made = await ask("setUp", {
    restore,
    phrase: $("phrase").value,
    password: $("new-password").value,
    network: $("network-choice").value,
    serverList: $("servers").value,
    birthday: $("birthday").value,
  });
  $("phrase").value = $("new-password").value = "";
  if (made.phrase) {
    $("backup-words").textContent = made.phrase;
    $("backup-birthday").textContent = made.birthday;
    $("backup").hidden = false;
    $("main").hidden = true;
  }
});
button("backed-up", async () => {
  $("backup-words").textContent = "";
  $("backup").hidden = true;
  await refresh();
});

// Using it.
button("copy", () => navigator.clipboard.writeText($("address").textContent));
button("unlock", async () => {
  await ask("unlock", { password: $("password").value });
  $("password").value = "";
});
$("all").addEventListener("change", () => ($("amount").disabled = $("all").checked));
button("prepare", () => ask("prepare", { address: $("to").value.trim(), amount: $("amount").value, all: $("all").checked }));
button("cancel", () => ask("cancel"));
button("send", async () => {
  const sent = await ask("send");
  $("to").value = $("amount").value = "";
  $("all").checked = $("amount").disabled = false;
  $("error").hidden = !sent.unsure;
  if (sent.unsure) {
    $("error").textContent = "The connection dropped while sending, so the payment may have gone out. Don't send it again: the next sync will tell.";
  }
});
button("sync", () => ask("sync"));
button("lock", () => ask("lock"));
button("remove", async () => {
  if (confirm("Remove this wallet? Without its recovery phrase, its coins are gone for good.")) await ask("remove");
});

api.runtime.onMessage.addListener((message) => {
  if (message?.type === "changed") refresh();
});

await refresh();
call("sync").catch(() => {});
