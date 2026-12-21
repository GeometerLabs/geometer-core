---
slug: verify-records
title: Verify records yourself
group: help
description: Build the open verifier, check an evidence pack against an anchor and an assessment certificate against a key, and learn what a pass does and does not show.
lede: Geometer's verifier and record formats are open source under Apache-2.0, so anyone can check Geometer's records without trusting Geometer. This page shows how to build the verifier and use it.
---
## what | What the open verifier is

[geometer-verify](https://github.com/GeometerLabs/geometer-verify) holds two things:

- **`geo-verify`**, a command-line program and Rust library that checks an exported **evidence pack** and an **assessment certificate** using only files you give it. It uses no network, no database and no Geometer installation.
- **The contract schemas** that the records follow, with generated Rust, TypeScript and Python code and shared test vectors.

It is licensed under Apache-2.0 and is in alpha, so the formats may still change. Geometer itself is closed source. A copy of `geo-verify` also ships with Geometer and is linked next to `geo`, but the point of the open repository is that a reviewer can build it from source, read the code that decides what "verified" means, and run it without installing Geometer.

## answers | What a result means

`geo-verify` answers one narrow question: do these bytes match what an anchor or key that you chose to trust says they should be?

Table: Results of geo-verify
| Result | Exit | Meaning |
| --- | --- | --- |
| Verified | 0 | The records have not changed since your saved anchor, or since a key you trust signed them. |
| Invalid | 1 | Something was edited, reordered, deleted, cut short, rewritten, or signed by the wrong or a revoked key. |
| Incomplete | 2 | The pack declares that part of the history is missing. What remains is still checked. |
| Unverifiable | 3 | Nothing you supplied covers this record, so nothing is claimed. A chain with no anchor can be rewritten together with its hashes. |
| Bad usage | 64 | The command was used wrongly or an input could not be read. |

> warning What a pass does not show: A pass is a check of integrity relative to the anchors and keys you supplied. It does not establish that what was recorded is true, that everything that happened was recorded, that an explanation was the real reason, or who the issuer is. If you hand it an attacker's anchor or key, it will say the attacker's records match. It does not rerun an assessment or judge whether a finding is correct. The implementation has not been independently audited, and a verifier built from the same source as the writer is a separate program, not an independent implementation.

## build | Build it

geometer-verify keeps one folder per Geometer product; the verifier is in the `agents/` folder. You need Rust. That folder pins the toolchain in `rust-toolchain.toml`, and rustup installs it on first use.

```Terminal
git clone https://github.com/GeometerLabs/geometer-verify
cd geometer-verify/agents
cargo build --locked --release -p geo-verify
# the program is at target/release/geo-verify
```

To run the tests, use `cargo test --locked`. The repository's README lists the further checks for the generated bindings.

## pack | Check an evidence pack

An evidence pack is a JSON file that holds one tenant's slice of the record: entries, signed checkpoints, the key log and any declared gaps. You get one from `geo prove export`. You also need at least one **anchor** that you saved earlier somewhere the pack's owner cannot change. See [Prove and certificates](/docs/evidence#anchors).

```Terminal
geo-verify pack.json --anchor anchor.json
echo $?
```

Table: Options for checking an evidence pack
| Option | What it does |
| --- | --- |
| `--anchor FILE` | An anchor to trust. Repeatable. Without one, the result is unverifiable. |
| `--require-profile classical\|pq\|hybrid` | Trust only checkpoints and anchors signed with every suite of that profile. |
| `--json` | Print a machine-readable report. |

The repository includes a small signed pack and two anchors to try, in `crates/geo-verify/tests/fixtures/profile`. All keys and seeds in the fixtures are public synthetic constants and must never be trusted for real data.

The same check from Geometer is `geo prove verify PACK --anchor FILE`. The [verify page](/verify) on this site runs the same core in your browser. Selected files stay on your device. It is the same implementation in a different interface, not an independent verifier.

## certificate | Check an assessment certificate

An assessment certificate (a report made by `geo assessment`) can be a folder with `bundle.json` and its evidence files, a `bundle.json` file, or a bare assessment record.

```Terminal
geo-verify assessment ./assessment-bundle --trust-key issuer-key.json
```

Keys come only from you, with `--trust-key` and `--key-log`, never from the bundle. A report with no key you trust is unverifiable (exit 3). A changed or wrongly signed report is invalid (exit 1). You can also pin what the certificate must be about and ask for freshness:

Table: Options for checking a certificate
| Option | What it does |
| --- | --- |
| `--trust-key FILE`, `--key-log FILE` | The key you trust, and its key log. |
| `--expect-revision`, `--expect-rule ID=sha256:...` | Pin the version of the code and the rules the certificate must be about. |
| `--status FILE` | Supply the report's signed status. |
| `--anchor FILE`, `--pack FILE` | Supply anchors and packs. |
| `--require-current`, `--max-status-age` | Ask for freshness. |

Run `geo-verify assessment --help` for the full list. Get the key file from the person who made the report by a route you trust, for example one they made with `geo assessment key`.

## formats | Formats and versions

The evidence pack is `geometer.evidence-pack` version 1 and the assessment bundle is `geometer.assessment-bundle` version 1. Inside a version, schema changes are additive only. The repository's documents describe the formats: the [evidence pack](https://github.com/GeometerLabs/geometer-verify/blob/main/agents/docs/evidence-pack.md) and the [contracts](https://github.com/GeometerLabs/geometer-verify/blob/main/agents/docs/contracts.md). To report a vulnerability in the verifier, see its security policy in the repository.

=> /verify | Verify in your browser | Check a supported evidence pack against anchors, locally.
=> /docs/evidence | Prove and certificates | How the records are made.
