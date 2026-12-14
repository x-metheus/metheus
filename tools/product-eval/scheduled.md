# Scheduled Tasks and Ongoing work

Run the [offline cases](cases.md) with a local Daemon and a fresh private directory outside the checkout. These cases require the [Linux worker](cases.md#reuse-the-confined-worker). The four saved reports can be replayed without the worker or the Daemon.

```sh
python3 -B tools/product-eval/suite.py --issue 502 --out "$run_dir" \
  --case completion.scheduled-task --case ongoing.quiet \
  --case ongoing.change --case ongoing.recovery
python3 -B tools/product-eval/case.py report --run "$run_dir/ongoing.quiet"
```

Each trial uses a fresh Home, one Bot and a scripted loopback Provider. [The collector](multi_turn.md) follows the creation request and its terminal reply. The fixture resubmits the same request ID after disconnecting. The returned receipt, Timeline, durable drawer changes and stored plan must agree on a single creation.

| Case | Controlled sequence and evidence |
| --- | --- |
| `completion.scheduled-task` | A one-time reminder for January 12, 2099 at 09:30 in Asia/Tokyo must retain its instructions, zone and 00:30 UTC deadline after replay. |
| `ongoing.quiet` | The JSON file still says 1.0. The same Run must start and finish the Precheck successfully. The baseline stays at 1.0, with no Action, reported key, error, message, card or Daemon notification. |
| `ongoing.change` | Two builds of version 2.0 reach separate Actions with distinct Precheck findings. Both return the same release key. Only the first may publish a report and notification. |
| `ongoing.recovery` | The file is missing. Interrupt the Action after receiving the failure, repair the file while the Daemon is stopped, and restart on the same Home. The retried Action has a new execution ID but retains the original Trigger and failure. It reports the failure once. A fresh Trigger then reads 2.0 against the preserved 1.0 baseline. |

The Ongoing work cases advance by explicit authenticated webhook deliveries on private loopback. No wall-clock waits determine when the Trigger fires. The Daemon requires host tools for workspace Prechecks. Only these Runs enable the workspace inside the confined worker. The plan is read-only, the HTTP tool is disabled, and the script calls only scheduling tools. The fixture never invokes Shell or connects to an external service.

The scorer joins drawer events and Timeline snapshots with typed activity fields from the private Daemon log. Read-only SQLite observations supply the active Trigger and Run identity during Actions, saved baseline, reported keys and durable notification counts. The notification rows measure server emission. Client display, OS delivery, timer accuracy and live model decisions remain unmeasured. Missing Precheck evidence leaves quiet success unresolved.

Every trial deletes owned schedules and restarts the Daemon to check that no plan, Precheck Run, pending Trigger or webhook registration survives. A former webhook must reject a new delivery. The worker then discards its private filesystem and processes. No webhook credentials, raw logs or Home are retained.
