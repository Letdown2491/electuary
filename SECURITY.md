# Security

## Reporting a vulnerability

Please report security problems privately, through GitHub: open the [Security tab](https://github.com/Letdown2491/electuary/security) and choose **Report a vulnerability**, or go straight to [a new advisory](https://github.com/Letdown2491/electuary/security/advisories/new). Don't open a public issue for them.

Say what you found, which version or commit it affects, and how to reproduce it. You'll get an answer within a week. Once a fix is released, the advisory is published, with credit to you unless you'd rather stay anonymous.

## What counts

Anything that could cost someone coins or privacy, or take a server down, for example:

- a way for a server to hide a wallet's payments, or make it accept a false chain or balance;
- a way for a server, or anyone watching the network, to learn which addresses a wallet owns beyond what [protocol v1](./docs/protocol-v1.md) section 9 already admits;
- a crash, hang or runaway memory use in the server or wallet caused by data from the network;
- a weakness in how the wallet file protects the recovery phrase;
- a way for a vault payment or setup message to make the wallet sign something other than what it showed, or accept a vault it can't spend from;
- a way past the server's limits that lets one client exhaust the server or its node.

Bugs in Scruple itself belong with [the Scruple project](https://github.com/scruple-money/scruple).

## Supported versions

Electuary is young: only the latest release gets fixes. Releases so far are for testing, and nobody outside the project has audited the code yet.
