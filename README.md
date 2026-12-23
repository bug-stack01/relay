# RELAY

A reliability and continuity layer for AI agents on Stellar.

## Escrow contract
| Function | Signed by | Effect |
|---|---|---|
| create_job | client | Locks the budget |
| assign | verifier | Sets the first agent |
| approve_milestone | verifier | Pays the current agent |
| reassign | verifier | Replaces a timed-out agent |
| refund | client | Returns unpaid funds after the deadline |

The verifier is trusted in this version: it runs tests off-chain and approves results.

## Build
    cargo test
    cargo build --release --target wasm32v1-none
