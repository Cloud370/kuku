# Upgrade kuku

Upgrading covers updating the binary, letting the managed local service hand off once idle, and verifying the config and bundled help versions.

## Update the binary

- **Build from source (Cargo):**
  ```bash
  cargo install --locked --git https://github.com/Cloud370/kuku --force kuku-app
  ```
- **Published releases:** Point your platform installer at the new release's `latest.json`. [Install a published release](../start/install.md#install-a-published-release)

## Managed service handoff

Launch the new binary as usual. Handoff is scoped per `KUKU_HOME`:

- **Same build:** Reuses the running managed service.
- **Newer version (or different build of the same version):** Replaces the managed service automatically once it is idle.
- **Older client against a newer running service:** Reports the newer running build without downgrading.

To run two versions side by side, give each its own `KUKU_HOME`.

If background tasks are still active during an upgrade, a newly launched TUI waits until they finish and connects automatically. An already-open TUI that disconnects during a version swap reports its current status and stays on its own binary when reconnecting. Check the running build and active tasks anytime with `kuku server status`.

> **Note:** The installer preserves existing Session files, but a newer build may be unable to read older Session formats. [Run the server](run-the-server.md) · [Sessions](../how-it-works/sessions.md)

## Verify your config

```bash
kuku --help
kuku config validate
```

Run `kuku config show` to confirm the default connection and exact model ID, then `kuku config validate` to verify the active path and loaded state. [Minimal config](../reference/config.md#minimal-config)

## Check the help version

Run `kuku server status` to inspect the running service version. New Turns read the `kuku-docs` pages bundled with that service. Resuming a Turn that already loaded the Skill preserves the recorded version of its resources (including when switching back to an older build). [Skill versions](../reference/skill-format.md#runtime-snapshotting)
