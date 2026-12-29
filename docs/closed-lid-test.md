# Keep awake with lid closed

**Setup → Display → Keep awake with lid closed** (`halo-power` + `halo-setup`) requests a temporary machine-wide sleep override on battery or AC power. Connecting or disconnecting power does not end the mode, and it has no timer.

## Usage

1. Keep the lid open. You may leave AC connected. On battery, Halo restores normal sleep and requests system sleep at 15% or less, or earlier if the optional **Low-battery sleep** rule is armed and its threshold is crossed.
2. Turn **Keep awake with lid closed** On and confirm the macOS administrator authorization prompt. Keep the Mac on a hard surface, never in a bag.
3. On lid close, Agent Halo requests display sleep (`pmset displaysleepnow`) while keeping the system awake. For immediate authentication on reopen, set **System Settings → Lock Screen → Require password after screen saver begins or display is turned off** to **Immediately** (Agent Halo never alters system Lock Screen settings).
4. Switch Off or quit Agent Halo to restore normal sleep, and wait for restoration to finish before storing the Mac.

If restoration does not complete, check `pmset -g` (`SleepDisabled 0` or absent means normal sleep is restored) or run `sudo /usr/bin/pmset -a disablesleep 0`.

## Native behavior

- Never saved as a persistent preference and never enables automatically on launch.
- Turning On requires explicit confirmation plus macOS administrator approval; preexisting sleep overrides or a closed lid block activation.
- The authorization helper checks battery power and charge again before enabling the override. A Mac on battery needs more than 15% charge and must meet any armed optional threshold.
- Unplugging at 15% or less ends a closed-lid override started on AC. Halo limits explicit requests to one per low-charge episode, including when the override was started after waking.
- The authorized helper registers a restore-only root `launchd` job and records a recovery claim before enabling the override. Switching Off or quitting Agent Halo ends the unprivileged holder process so the root job restores normal sleep automatically without a second admin prompt.
- The root job validates PID, UID, start time, and boot identity before clearing its claim and never enables the override itself.

## Verification

- `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-power` covers state transitions, lease validation, and mocked command behavior.
- Real administrator authorization, lid-close display sleep, and hardware wake/lock behavior remain supervised hardware checks.
