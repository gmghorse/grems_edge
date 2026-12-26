# Cloud connection

Set the cloud WebSocket address in Settings and save. The edge connects as a
client and reconnects with a delay after a disconnect. An empty address disables
the connection. The edge ID is stored in `edge_config` under `edge_id` and is
generated on the first connection.

The cloud must accept WebSocket connections at the configured address. Messages
are JSON text frames. The edge sends a snapshot on connection and at the
The edge sends snapshots every 10 seconds while idle and every 1 second while
any session is active. The edge generates session IDs; the cloud must use those
IDs from command results and snapshots.

## Edge to cloud

```json
{
  "type": "edge.status",
  "edge_id": "edge-uuid",
  "timestamp": "2026-11-30T12:00:00Z",
  "chargers": [{
    "charger_id": "charger-uuid",
    "ocpp_identity": "CP-001",
    "online": true,
    "connectors": [{
      "connector_number": 1,
      "status": "Charging",
      "error_code": null,
      "session": {
        "session_id": "edge-session-001",
        "command_id": "start-001",
        "status": "Charging",
        "transaction_id": 42,
        "power_w": 7200,
        "energy_wh": 400,
        "measured_at": "2026-11-30T12:00:00Z",
        "current_a": null,
        "voltage_v": null,
        "soc_percent": null,
        "wallet_id": "wallet-001",
        "allocation_id": "allocation-001",
        "hold_id": "edge-session-001",
        "currency": "NGN",
        "rate_minor_per_kwh": 25000,
        "budget_minor": 25000,
        "spent_minor": 10000,
        "budget_status": "active"
      }
    }]
  }]
}
```

Values can be null when the charger has not reported them. The snapshot contains
charger, connector, and active-session state. Completed sessions are sent
separately from the durable outbox and acknowledged by session ID.

The cloud should acknowledge each completion after persisting it:

The edge sends each completion as:

`{"type":"session.completed","session_id":"edge-session-001","status":"Completed","energy_wh":4000,"ended_at":"2026-11-30T12:15:00Z","stop_reason":"Local"}`

{"type":"session.completed.ack","session_id":"edge-session-001"}

The edge stores completion records in its local outbox and sends them
individually until the matching acknowledgement is received. The cloud should
deduplicate completion records by session ID.

After receiving an `edge.status` message, the cloud should acknowledge it:

```json
{"type":"edge.status.ack","snapshot_id":"snapshot-uuid"}
```

The `snapshot_id` must exactly match the ID in the received snapshot. The edge
retries the latest unacknowledged snapshot after 10 seconds and sends a fresh
snapshot after reconnecting. The cloud should treat duplicate snapshots as
idempotent.

Charger settings are applied after each accepted BootNotification:
LocalAuthorizeOffline, HeartbeatInterval, and MeterValueSampleInterval.

## Cloud to edge

The cloud sends `wallet.allocate`, `charging.start`, `charging.stop`,
`edge.status.ack`, and `session.completed.ack` messages.

The edge sends `edge.status`, `session.completed`,
`wallet.allocation.result`, `command.result`, and `message.error` messages.

## Cloud responses

The cloud should respond to each edge message as follows:

### `edge.status`

Acknowledge the snapshot using its exact `snapshot_id`:

`{"type":"edge.status.ack","snapshot_id":"snapshot-uuid"}`

### `session.completed`

Persist or deduplicate the completion using `session_id`, then acknowledge it:

`{"type":"session.completed.ack","session_id":"edge-session-001"}`

### `balance.overshoot`

Record `owed_minor` against the wallet, then acknowledge the debt record:

`{"type":"balance.overshoot.ack","session_id":"edge-session-001"}`

### `wallet.allocation.result`

This is already the edge response to `wallet.allocate`; the cloud does not
send another response. Continue only when `status` is `accepted`.

### `command.result`

This is already the edge response to `charging.start` or `charging.stop`.
For an accepted start, persist the returned `session_id` and use snapshots as
the authoritative session state. For `rejected` or `unknown`, reconcile the
latest snapshot before retrying.

### `message.error`

Correct the invalid request and resend it with a new request or command ID.
Do not acknowledge malformed messages as successful.

First send `wallet.allocate` and wait for an accepted
`wallet.allocation.result` on the same WebSocket. See the allocation example
below. Then send `charging.start` with the same wallet, allocation and currency.

```json
{"type":"charging.start","command_id":"start-001","charger_id":"charger-uuid","connector_number":1,"id_tag":"CLOUD001","wallet_id":"wallet-001","allocation_id":"allocation-001","currency":"NGN","rate_minor_per_kwh":25000}
```

Use a unique command ID per request and an OCPP idTag of at most 20 characters.
All fields in the start example are required. IDs are strings. The connector
number and rate are positive integers. The charger ID is the edge database ID
from `edge.status`, and the rate is in currency minor units per kWh.
The edge generates the session ID, sends RemoteStartTransaction to the charger,
and returns the generated session ID in the accepted command result. The
pending start links the subsequent StartTransaction to that session ID. The
cloud should use snapshots as the source of truth for its session list.

```json
{"type":"charging.stop","command_id":"stop-001","session_id":"edge-session-001"}
```

The edge looks up the OCPP transaction and sends RemoteStopTransaction.
The response to either request has this shape.

```json
{"type":"command.result","command_id":"start-001","status":"accepted","session_id":"edge-session-uuid"}
```

Status can be `accepted`, `rejected`, or `unknown`. Acceptance indicates the
charger accepted the command. Use session snapshots to determine whether
charging actually started or stopped. Retry a command with the same ID to
retrieve its recorded result. If the result is unknown, reconcile session state
before issuing a new command.

## Start and stop scenarios

These examples describe the intended cloud workflow and the edge's current
responses. A command result describes the request. Session snapshots describe
what the charger actually did.

### Start charging

| Scenario | Edge response or behavior | Cloud action |
|---|---|---|
| Connector is free and charger accepts the start | `accepted` | Show starting until a session appears as Charging. |
| Charger rejects the remote start | `rejected` with charger response | Show that the charger declined. Refresh connector state. |
| Connector already has an active session | `unknown` with an error | Show the existing session and do not start another. |
| Charger or connector is unknown | `unknown` with an error | Refresh the station list and correct the selection. |
| Session ID already exists | `unknown` with an error | Look up that session before creating a new request. |
| Wallet allocation is missing or insufficient | `unknown` with an error | Check the allocation and its available funds. |
| Start request has missing or invalid values | `unknown` for invalid values, or `message.error` if JSON cannot be decoded | Correct the request. |
| Charger is offline, disconnects, or does not reply in time | `unknown` | Check the session and connector state before trying again. |
| Remote start fails before a session begins | `rejected` or `unknown` | The edge releases the pending start and local hold; retry with a new command ID after reconciling the charger. |
| Charger accepts the start but never sends StartTransaction | Pending start expires after two minutes | The edge releases the pending start and local hold automatically. |
| Charger accepts but never sends StartTransaction | `accepted` can still be returned | Keep the UI in starting state with a timeout. Check status before retrying. |
| Cloud repeats the same command ID and payload | Recorded result is returned if available | Reuse the same ID after a lost response. |
| Cloud reuses a command ID with different data | `rejected` | Use a new ID for a new request. |
| Two starts arrive together for one connector | Both can pass the active-session check before a session exists | Serialize requests per connector in the cloud. The edge does not yet reserve the connector atomically. |

Example start rejection

```json
{"type":"command.result","command_id":"start-002","status":"unknown","error":"Connector already has an active session"}
```

### Stop charging

| Scenario | Edge response or behavior | Cloud action |
|---|---|---|
| Active session and charger accepts the stop | `accepted` | Show stopping until the session ends. |
| Charger rejects the remote stop | `rejected` with charger response | Refresh the session and show that the charger declined. |
| Session already ended before the stop arrives | `unknown` with `Session has already ended` | Treat the desired state as reached. Show the completed session. |
| Session ID is unknown | `unknown` with `Unknown session` | Refresh session state and check the ID. |
| Session has no OCPP transaction ID | `unknown` with an error | Wait for session creation or reconcile the session. |
| Connector record is missing | `unknown` with an error | Refresh station data and investigate the missing connector. |
| Charger is offline, disconnects, or does not reply in time | `unknown` | Check whether the session ended before sending another stop. |
| Stop was accepted but StopTransaction has not arrived | `accepted` can still be returned | Show stopping and wait for a completed session snapshot. |
| The user taps stop twice with the same command ID | Recorded result is returned if available | Keep the original request ID. |
| A delayed stop reaches the edge after the session ended | `unknown` with `Session has already ended` | Display the completed session. Do not stop a newer session on the same connector. |
| Two different stop commands arrive while the session is active | Both may be sent to the charger | Deduplicate or serialize requests per session in the cloud. |

Example delayed stop

```json
{"type":"command.result","command_id":"stop-002","status":"unknown","error":"Session has already ended"}
```

### Network delays and reconciliation

- A lost response does not mean the charger refused the request. Resend the
  identical command ID to retrieve the recorded result.
- If a command is still processing or its result is unknown, compare the latest
  session ID, connector state and timestamps. Avoid issuing a new command until
  the outcome is clear.
- A cloud stop always names the session ID. A later session on the same connector
  must retain its own ID.
+ On reconnect, the cloud receives a fresh snapshot of the current charger,
  connector, and active-session state. Completed sessions are delivered
  separately from the durable outbox.
- The edge currently reports charger timeouts and connection errors as
  `unknown`. A repeated command whose result was never saved also returns
  `unknown`. Cloud reconciliation is required.
- Validation before command processing can return `rejected` with an error,
  while validation during processing currently returns `unknown` with an
  error. Charger rejections include `response`. Clients should inspect the
  error and reconcile state when the outcome is unclear.

This layer assumes a cloud endpoint is supplied separately. It does not implement
the cloud server, authentication, billing, or guaranteed delivery of every
historical telemetry sample. No database tables are created at startup. The
existing edge_config, inbound_commands, pending_starts, sessions,
ocpp_transactions and meter_values tables must be present.

## Wallet allocations and local holds

The cloud allocates an exclusive spending limit to this edge before charging.
The cloud must prevent the same funds being allocated to another edge or spent
elsewhere. The edge cannot verify the cloud ledger. No cloud round trip is
needed to create or increase a local hold.

Send an allocation on the WebSocket

```json
{"type":"wallet.allocate","request_id":"alloc-request-001","wallet_id":"wallet-001","allocation_id":"allocation-001","currency":"NGN","limit_minor":1000000}
```

The edge replies with `wallet.allocation.result` and the request ID, with status
`accepted` or `rejected`. Repeating the same allocation is idempotent.

```json
{"type":"wallet.allocation.result","request_id":"alloc-request-001","status":"accepted","error":null}
```

For a rejection, `error` contains the reason. Send `limit_minor` as an integer
in minor units. For NGN, 100 minor units equal ₦1. The edge saves the allocation
in its local database before replying.
Allocation IDs and limits are immutable. Use a new ID for a separately funded
allocation. Keep the old allocation reserved in the cloud until reconciled.

Start with the allocation and a fixed rate

```json
{"type":"charging.start","command_id":"start-001","charger_id":"charger-uuid","connector_number":1,"id_tag":"CLOUD001","wallet_id":"wallet-001","allocation_id":"allocation-001","currency":"NGN","rate_minor_per_kwh":25000}
```

The edge reserves one kWh worth of money locally. At 80% of the session's
cumulative reservation it adds up to another kWh from the unreserved allocation.
Other sessions share the same allocation. If no funds remain, the edge requests
a stop near the confirmed limit. It also requests a stop for stale meter
readings. Stopping is best effort and charger latency can cause overshoot.

The edge may still process wallet allocations and charging budgets internally,
but wallet balances and settlement records are not included in `edge.status`.
The cloud should use the charger and active-session data only for this snapshot.

Note: `balance.overshoot` messages and acknowledgements are no longer used.
Overshoot debt is derived from `spent_minor` in the detailed
`session.completed` message.

## Complete message reference

### Edge to cloud

```json
{"type":"edge.status","snapshot_id":"snapshot-001","edge_id":"edge-001","timestamp":"2026-11-30T12:00:00Z","chargers":[]}
```

```json
{"type":"session.completed","session_id":"edge-session-001","status":"Completed","energy_wh":4000,"ended_at":"2026-11-30T12:15:00Z","stop_reason":"Local"}
```

```json
{"type":"balance.overshoot","wallet_id":"wallet-001","allocation_id":"allocation-001","session_id":"edge-session-001","currency":"NGN","owed_minor":5000}
```

```json
{"type":"wallet.allocation.result","request_id":"alloc-001","status":"accepted","error":null}
```

```json
{"type":"command.result","command_id":"start-001","status":"accepted","session_id":"edge-session-001"}
```

```json
{"type":"message.error","error":"Invalid charging.start request"}
```

### Cloud to edge

```json
{"type":"edge.status.ack","snapshot_id":"snapshot-001"}
```

```json
{"type":"session.completed.ack","session_id":"edge-session-001"}
```

```json
{"type":"balance.overshoot.ack","session_id":"edge-session-001"}
```

```json
{"type":"wallet.allocate","request_id":"alloc-001","wallet_id":"wallet-001","allocation_id":"allocation-001","currency":"NGN","limit_minor":1000000}
```

```json
{"type":"charging.start","command_id":"start-001","charger_id":"charger-001","connector_number":1,"id_tag":"RFID-001","wallet_id":"wallet-001","allocation_id":"allocation-001","currency":"NGN","rate_minor_per_kwh":25000}
```

```json
{"type":"charging.stop","command_id":"stop-001","session_id":"edge-session-001"}
```
