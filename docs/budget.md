# Shared Boat budget

Every Burst process using the same local `BURST_HOME` shares one ledger. Limits are optional. They cover Boat launches made through this copy of Burst, including resumptions and pool creation. Other machines, other state directories and direct provider calls have separate accounting. Use the provider's own billing controls as well.

```sh
burst budget set --starts 10 --workers 2 --seconds 7200
burst budget status --json
```

The next command starts paid workers. Run it only with authorization.

```sh
burst map --boat --ttl 600 --timeout 90 -w 2 -j 6 -- python3 simulate.py --seed '{i}'
```

This batch needs two starts, two free slots and 1,200 worker-seconds. Burst locks the ledger and saves the reservation for the entire request before contacting Boat. A rejected request starts zero workers. A failed canary releases unused slots. Live pools count even while idle.

`--timeout` limits one task. `--ttl` requests a sandbox lifetime. For one-off workers the default TTL uses the task count, retry count and timeout, capped at 86,400 seconds. Pools require an explicit TTL. Allow time for setup, all tasks, retries and result collection. The provider controls when expired workers are actually cleaned up.

## Optional price model

Supply conservative rates for your account, including any launch fees. Values below illustrate the arithmetic.

```sh
burst budget set --usd 2 --hourly 0.50 --per-start 0.05
```

A single worker with a 3,600 second TTL reserves $0.55 at these example rates. Money uses integer millionths of a dollar. The model includes launch fees, reserved time and the larger of elapsed-time cost and reported machine usage for settled workers. Rates apply across the current accounting period. An unexpectedly high price, delayed shutdown, or other fee can exceed the estimate. This is a local admission check, and your provider determines the actual invoice.

`budget set` keeps omitted limits. `budget reset` begins a new period after every reservation is settled. `budget clear` removes limits and keeps usage. Setting `--starts 0` blocks new launches.

## Interrupted workers

A failed start or lost connection may leave a worker running. Burst keeps the reservation until shutdown is confirmed. A successful stop with missing usage consumes at least the full reserved time.

1. Run `burst budget status`. Match the sandbox ID or reservation label with the provider's list. Check the active account and organization.
2. Stop any surviving sandboxes belonging to that request. Use `burst pool close NAME` for a known pool.
3. After independently confirming shutdown, use `burst budget reconcile RESERVATION --confirm-stopped` for an orphan. For a pool whose workers have all been stopped externally, use `burst pool close NAME --confirm-stopped`. These commands only update Burst's records and charge the full reserved time for an attempted launch.
