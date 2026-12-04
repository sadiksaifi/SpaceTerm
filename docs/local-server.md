# Working with SpaceTerm Core on This Mac or This Computer

The desktop and SpaceTerm Core on the same computer use your operating-system account's authority. They do not pair or open a credential store. Independent clients retain nonsecret identities so their views, attachments and Pane control survive relaunch. [ADR 0027](adr/0027-trust-paired-clients-equally.md) owns the trust decision.

Installed Preflight and Release desktop launch connects to the account-local SpaceTerm Core and presents its retained Workspaces in the main Workspace Window. Closing client windows and quitting the client leave Core-owned terminal programs running; [ADR 0049](adr/0049-own-status-controls-in-the-desktop-client.md) defines the client and status-menu lifetime. A deliberately stopped SpaceTerm Core stays stopped until the person chooses Start or opens SpaceTerm themselves under [ADR 0030](adr/0030-start-servers-at-boot-independently-of-clients.md). Settings > Machines retains service management. The `core:*` mise tasks select the Development identity unless their help asks for an identity; status never starts SpaceTerm Core.

## Running current Development source

Run `mise run development` to build and start the client and a foreground Development SpaceTerm Core from the current source, including uncommitted edits. This workflow needs no production signing credentials, signed SpaceTerm Core package, prior SpaceTerm Core installation or service registration. It uses the current protocol and Core-owned Workspaces. [ADR 0030](adr/0030-start-servers-at-boot-independently-of-clients.md) owns this lifetime exception.

The command owns the run through a private connection to the client and an input pipe to its foreground SpaceTerm Core; it does not recover process ownership from saved PIDs. Ctrl+C, termination or complete client exit ends its client, SpaceTerm Core and Terminal Sessions and removes its runtime resources. Closing client windows leaves the run available in the status area. Development Settings and Workspace organization remain for the next run; retained Panes start fresh shells under [ADR 0043](adr/0043-start-restored-shells-on-first-use.md). A conflicting SpaceTerm Core remains untouched. End its owning run or explicitly manage its installed service before retrying; never delete a socket or signal a saved PID to bypass ownership checks.

Installed Preflight exercises the persistent service lifecycle. `mise run preflight:install:macos` or `mise run preflight:install:linux` builds, verifies and installs it without production signing credentials. Preflight SpaceTerm Core packages use separate nonproduction trust; Release rejects those signatures. Production release trust and service policy remain separate from the foreground Development workflow.

## Controls without the desktop

Install SpaceTerm Core as described in [Install SpaceTerm Core](#install-spaceterm-core). Run `spaceterm --help` for service controls. Development and Preflight use their own launcher names under [ADR 0012](adr/0012-derive-one-application-identity-from-the-build.md). macOS service setup requires a logged-in Aqua session. Linux service setup requires linger authorization.

`mise run core:service status` builds the source CLI and reads the Development service. The task also accepts `setup`, `start`, `stop`, `restart` and `update`. Setup accepts `--network` and `--automatic-start`; a destructive preview supplies `--confirm TOKEN` for the repeated action. These commands administer installed service state separately from the foreground `development` run. [.mise.toml](../.mise.toml) owns the task's arguments; [the CLI command tree](../crates/spaceterm-cli/src/args.rs) owns the `spaceterm` grammar.

## Signed SpaceTerm Core packages

For installed applications, the desktop startup adapter in [src/local_startup.rs](../src/local_startup.rs) prepares or reuses the account service on a worker. Existing service policy selects the approved installation. Launch does not select a newer package. Only the window the person's own launch of SpaceTerm opens reverses Stop, as Start does; a launch macOS makes at login and a window reopened in the running client leave Stop in force.

Fresh service setup requires an independently signed SpaceTerm Core archive and signature for the desktop's application identity and native target. The signed manifest declares its protocol major. The client requires its own protocol major; client and SpaceTerm Core versions and commits may differ. Packaged desktops carry this pair in their resources. Signing happens during package preparation, never during app launch.

The default Development command does not use a signed SpaceTerm Core package. Explicit source clients that exercise installed service startup must supply both `SPACETERM_CLI_ARCHIVE` and `SPACETERM_CLI_SIGNATURE` when compiling and launching. Prepare a package with `mise run core:package --identity spaceterm-development`, then point those variables at its archive and adjacent `.sig` file. Compilation pins the complete archive SHA256. A client compiled without a pair has no package until rebuilt, even if a pair appears at launch. Existing approved service policy needs neither variable. A sibling `spaceterm` executable is never an approved retained service runtime.

Packaging prepares the signed SpaceTerm Core package before compiling the desktop. The same variables can select an existing signed pair without recompressing it or matching its version to the client. Package verification compares the embedded archive with the digest reported by the desktop's `--build-info`. A running client refuses a different archive placed at its installation path and asks for a client restart.

When startup has no usable SpaceTerm Core state, recovery fills the window beneath its window controls. The Machine Settings action remains available there. A missing SpaceTerm Core package and a package that fails verification have separate explanations. Usable Workspaces from another connected Machine keep the normal Workspace presentation.

On Linux without linger, SpaceTerm Core runs while you are logged in and stops at logout. `spaceterm pair` and SSH Setup require linger under [ADR 0030](adr/0030-start-servers-at-boot-independently-of-clients.md). Setup cancellation before service mutation preserves the previous policy; admitted service registration or Start is observed to completion without claiming rollback.

To end the Terminal Sessions of This Mac or This Computer while SpaceTerm Core keeps running, preview the action and copy its exact token:

```sh
spaceterm --machine local end-all-sessions
spaceterm --machine local end-all-sessions --confirm TOKEN
```

Use `--json` to read the preview from `data.confirmation`, including `token`, `expires_at` and `effects.sessions`. A preview exits 3; confirmation succeeds with exit 0 and reports `data.ended`. A wrong, expired or stale token reports `changed` and ends nothing. A paired `--machine` selector reports `local_only` and exits 5. [ADR 0048](adr/0048-end-all-sessions-from-the-selected-servers-settings.md) owns the action and its confirmation scope.

## Finish an interrupted update

An update that stopped SpaceTerm Core and never started it again leaves `spaceterm status` reporting `activation_unresolved`. Start Core resumes it: it starts the Pending Version, or returns to the version it ran before, and keeps the Machine ID, pairings, Workspace organization and startup policy. [ADR 0034](adr/0034-confirm-server-update-restarts-and-explain-incompatibility.md) owns the recovery.

On Linux, processes that Terminal Sessions left running can stay in the stopped service, and systemd won't start SpaceTerm Core again while they do. This lists them first, ends exactly those only if the service itself is still stopped, then starts SpaceTerm Core. A Core that starts meanwhile is never among them:

```sh
unit=com.peblon.spaceterm.core.service
left=$(cat "/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$unit")/cgroup.procs" 2>/dev/null)
case "$(systemctl --user show -p ActiveState --value "$unit"):$(systemctl --user show -p MainPID --value "$unit")" in
inactive:0|failed:0) [ -z "$left" ] || kill $left; sleep 2; spaceterm start ;;
*) echo "SpaceTerm Core's service is active, so nothing was ended." ;;
esac
```

If the service stays active while `spaceterm status` reports `activation_unresolved`, the update's helper ended before it stopped SpaceTerm Core. Stop it with `systemctl --user stop com.peblon.spaceterm.core.service`, which ends its Terminal Sessions, then run `spaceterm start`. Preflight uses `com.peblon.spaceterm-preflight.core.service` and `spaceterm-preflight`. Restarting the computer also ends those processes; run `spaceterm start` afterwards. Add Machine offers the same recovery over SSH under [ADR 0029](adr/0029-enroll-remote-servers-through-add-server.md).

## Add a remote Machine

Use Settings > Machines > Add Machine… with SSH Setup or an Invitation Link. [ADR 0029](adr/0029-enroll-remote-servers-through-add-server.md) owns setup authority, consent, completion and cancellation. Both methods save a paired QUIC connection. Configure normal OpenSSH destinations outside SpaceTerm; SSH configuration is used only for setup.

Setup rejects SSH executable or runtime configuration paths containing whitespace or shell metacharacters before starting SSH, because OpenSSH leaves them unquoted in generated hop commands. System SSH `Include` paths must be absolute because `-F` treats included files as user configuration and resolves relative system includes under `~/.ssh`; platform defaults already use absolute paths. User configuration includes retain normal OpenSSH behavior.

Enter an SSH destination to begin setup. The evaluated OpenSSH HostName supplies the QUIC address with the build identity's UDP port under [ADR 0052](adr/0052-carry-paired-connections-over-quic.md). The optional Network Address disclosure accepts a DNS name or IP address and an optional UDP port. SSH aliases and ProxyJump can reach a computer without making its QUIC endpoint reachable; use the override when the client needs a different address. Turning on Network Access requires approval of the reachable address and SpaceTerm Core's listener. Installation and startup do not complete setup until credentials and the connection are saved, SSH resources close and QUIC admission succeeds. If setup fails, review its reported service and pairing effects before retrying.

Once added, choose New Remote Workspace…, select that Machine in the Machine Chooser, then select a directory on it. Terminal work, status, reconnect, relaunch, Try Again and pairing cleanup use QUIC under [ADR 0052](adr/0052-carry-paired-connections-over-quic.md). The CLI can Restart and Update a running paired Machine and change its Network Access through [the service lane](adr/0057-administer-servers-over-the-service-lane.md). Stop, Start, setup, invitations, unpairing other devices, End All Sessions and a Network Access change that leaves no connected device a route stay on the Machine itself. Saved addresses are read-only; add the Machine again to use a different address. [ADR 0056](adr/0056-install-and-pair-servers-from-their-own-command-line.md) describes CLI enrollment and its address override.

To rename a CLI Saved Connection, run `spaceterm machine rename penguin lab`, then select it with `spaceterm --machine lab`. Add `--json` for the result envelope. This changes only the CLI's saved name; [ADR 0056](adr/0056-install-and-pair-servers-from-their-own-command-line.md) owns rename behavior and separation from desktop connections.

### Reach one Machine over the LAN and a tailnet

SpaceTerm Core listens at one of its computer's addresses, or on all interfaces. All Interfaces binds `0.0.0.0` and `[::]` at the same UDP port and answers each client from the address it dialed. It listens on every network the computer is on, including public networks and any network it joins later. Only paired devices are admitted. Choose it in Settings > Machines on that computer, or run the service command there:

```sh
# Preflight on Linux
"$HOME/.local/bin/spaceterm-preflight" setup --network all
```

Run `spaceterm-preflight status` to show where SpaceTerm Core listens. `setup --network` also takes `off`, an IP address, `IP:PORT`, or `[IPV6]:PORT`, and refuses an address the computer doesn't have. Widening from one address to all interfaces at the same port keeps connected devices. Any other change disconnects devices connected over the network; their pairings stay.

With all interfaces, add the Machine once per route, for example once by its LAN address and once by its MagicDNS name. Each route is its own Saved Connection to the same Machine. SSH Setup enrolls the address that client reached or its Network Address override, so it reaches the Machine over any route SSH reaches. An Invitation Link carries one address. Invite Device offers the computer's addresses and starts with the one its routing table suggests; without that suggestion SpaceTerm Core picks its first address that no container or virtual machine bridge holds. A device on a network the link's address doesn't reach can enter the route's name or address in the Invitation method's Network Address disclosure, or in `machine add --address`. A saved address can't change, so choose the route before adding the Machine.

## Install SpaceTerm Core

The desktop executable is `spaceterm-desktop` on Linux. SpaceTerm Core's `spaceterm` executable runs its account service and controls it. A SpaceTerm Core installation needs no desktop, graphics driver or credential store to run its local commands.

On Linux:

```sh
curl -fsSL https://github.com/sadiksaifi/SpaceTerm/releases/latest/download/install.sh | sh
spaceterm setup --network off
```

The installer installs the Release build of SpaceTerm Core beside any version already installed and creates `~/.local/bin/spaceterm`. It does not register or start a service. `--desktop` also installs the desktop app. [The installer](../packaging/install.sh) lists its options and owns its verification. On a Mac, install the desktop app from its disk image or Homebrew cask; there is no macOS installer script. On a computer with the desktop, Settings > Machines > Command Line Tool creates the same launcher, also for Preflight and Development. [ADR 0054](adr/0054-use-one-headless-executable.md) owns launcher selection and replacement.

```sh
spaceterm uninstall
```

Uninstall previews any Terminal Sessions it would end and changes nothing until you confirm, also while SpaceTerm Core is stopped. Workspace organization, Machine Settings, paired devices and the CLI's Saved Connections stay on disk unless you add `--delete-data`. The preview prints the command that confirms it with `--confirm TOKEN`. On Linux, `install.sh --uninstall` runs the same command. [ADR 0054](adr/0054-use-one-headless-executable.md) owns service and launcher removal.


## Cross-target artifact catalogs

Standard Development and Preflight commands prepare signed SpaceTerm Core packages for both supported targets from the current working tree, including uncommitted edits. macOS builds natively on a Mac so the CLI can use Security.framework. Cargo and Zig cross-build Linux locally. A Linux host needs `SPACETERM_CLI_ARTIFACTS` pointing at a Mac-built catalog. Its macOS artifact must carry the same signed source digest as the Linux checkout. The pinned tools and Rust targets live in [.mise.toml](../.mise.toml) and [rust-toolchain.toml](../rust-toolchain.toml).

Catalog preparation refuses source changes during preparation and keeps separate Cargo outputs under `$CARGO_TARGET_DIR/core`, or `target/core` when no target directory is set. `mise run core:catalog --help` describes standalone preparation. Matching-host packages receive native executable, signature and PTY checks. Foreign packages receive signature, static target, dependency and resource checks; acceptance also requires native verification on their own targets. Release packaging retains native production signing.

Clients read `core-artifacts` in their installation resources. Each target contains `artifact.tar.gz`, raw `artifact.sig` and lowercase `artifact.sha256`. Before offering installation, verification checks signature, identity, target, complete digest, resources and protocol requirements and retains those verified bytes. A missing package and failed verification have distinct results. A usable approved installation requires no replacement catalog. Source clients may select an isolated catalog through `SPACETERM_CLI_ARTIFACTS`.

## Native setup verification

`mise run core:setup:native:test [test]` selects an ignored test in [the native setup fixture](../src/platform/unix_adapter_tests/core_setup.rs). Use a test binary compiled for Preflight and confirm the disposable account first. Set `SPACETERM_SETUP_NATIVE_DESTINATION`, `SPACETERM_SETUP_NATIVE_IDENTITY=spaceterm-preflight` and `SPACETERM_SETUP_NATIVE_EXPECT` to `missing`, `ready` or `stopped`. Optional `SPACETERM_SETUP_NATIVE_ADDRESS` overrides the derived QUIC address; `SPACETERM_SETUP_NATIVE_EXPECT_ADDRESS` verifies its canonical authority. Checks for a missing SpaceTerm Core need a signed `SPACETERM_CLI_ARTIFACTS` catalog; the damaged-package test also needs its `SPACETERM_SETUP_NATIVE_TARGET`.

Compile this task with `SPACETERM_PACKAGED=1` and the matching Preflight `SPACETERM_CLI_ARCHIVE` and `SPACETERM_CLI_SIGNATURE` pair. Keep those build inputs fixed across invocations so credential creation and cleanup use the same executable.

For default-DNS acceptance, `SPACETERM_SETUP_NATIVE_HOSTNAME_OVERRIDE` prepends a HostName for the selected alias in a private fixture configuration. It includes the existing user configuration and preserves normal host-key verification. Set the independent expected address and leave the address override unset. The fixture removes its private configuration before QUIC work.

The default acceptance test requires a usable native credential store and `SPACETERM_SETUP_NATIVE_EXPOSE=1`. `SPACETERM_SETUP_NATIVE_INSTALL=1` for a missing SpaceTerm Core or `SPACETERM_SETUP_NATIVE_START=1` for a stopped one permits the corresponding approval inside the same setup attempt. Operating-system authorization remains separate. The fixture owns only its created Workspaces and pairing; approved service installation, startup and Network Access are real effects.

Consent, cancellation, credential and save-failure tests have separate function names and preconditions in the fixture. The lost-enrollment-reply test needs a ready SpaceTerm Core, working native credentials and reachable QUIC. The Linux authorization refusal test needs a missing Linux service with linger disabled, `SPACETERM_SETUP_NATIVE_TARGET=x86_64-unknown-linux-gnu` and `SPACETERM_SETUP_NATIVE_AUTHORIZATION=unavailable`. For the ready-Core consent test, choose an endpoint that differs from the active policy or a disabled listener.

## Connections

Each desktop client holds one work connection per Machine: the account-local Unix socket, or QUIC for a paired Machine. Every Pane, edit, inventory read and Settings read of that client shares it. Two uses open a connection of their own: each open directory picker, so SpaceTerm Core cancels its reads when the picker closes, and the check for running Terminal Sessions when the client quits. Pings on the live connection judge its health, so a client opens a new connection only after the previous one ends. [ADR 0050](adr/0050-push-terminal-presentation-over-one-multiplexed-connection.md) owns the exchange. A different work major refuses work admission; [the service lane](adr/0057-administer-servers-over-the-service-lane.md) remains available for CLI administration across that mismatch.

## Paired connections

Desktop Saved Connections and restricted unpair recovery live in `direct-device-connections.json` in private client data, outside the Settings Document. [ADR 0058](adr/0058-derive-agent-identities-at-admission.md) owns the CLI's separate connection and journal layout. SpaceTerm Core keeps listener policy, trust and pairing grants in `direct.json`. Invitations are never retained. [ADR 0028](adr/0028-use-spaceterm-protocol-over-every-client-connection.md) owns enrollment and [ADR 0052](adr/0052-carry-paired-connections-over-quic.md) the transport; [ADR 0038](adr/0038-unpair-devices-without-blocking-local-connection-removal.md) owns removal and recovery.

[ADR 0004](adr/0004-resolve-application-directories-by-xdg-convention.md) owns credential storage, the CLI-only private file fallback, the Preflight Keychain policy and credential access failures. In the desktop, the first connection attempt after launch can request Keychain approval. Later automatic retries do not prompt; Resume explicitly requests access again.

`mise run core:direct:build` prepares the two-host verification helper. Its help defines the exact idle Development scope for `core:direct:smoke`; executing the built helper preserves its signature. `core:direct:credentials:native:test` separately verifies and removes two randomly scoped native-store items. `mise run test:native:macos` verifies the Preflight store in a throwaway Keychain.

## Update SpaceTerm Core on This Mac or This Computer

Updating SpaceTerm Core takes two steps. First SpaceTerm Core downloads and verifies a Pending Version beside the running version, which ends nothing, under [ADR 0040](adr/0040-install-core-versions-from-the-feed-a-push-or-a-local-archive.md). Then Restart Core moves SpaceTerm Core to it under [ADR 0034](adr/0034-confirm-server-update-restarts-and-explain-incompatibility.md). Settings > Machines, status controls and local incompatibility recovery offer the same restart. Cancel leaves the approved runtime and Terminal Sessions running. Confirmation binds the observed installation, run and Stop policy. A changed observation requires fresh confirmation. Updating ends every client's Terminal Sessions, preserves the Machine ID and Workspace organization and respects deliberate Stop.

Choosing Restart Core again resumes the original admitted local operation. `spaceterm update` only installs a Pending Version, and `spaceterm restart` moves SpaceTerm Core to it. A Pending Version that does not become ready returns SpaceTerm Core to the version it ran, which then skips that version. Recovery never selects newer bytes or repeats uncertain Stop or Start dispatch. [ADR 0040](adr/0040-install-core-versions-from-the-feed-a-push-or-a-local-archive.md) owns installation, and [ADR 0034](adr/0034-confirm-server-update-restarts-and-explain-incompatibility.md) owns the restart and its return.

Restart Core waits for the old SpaceTerm Core to exit. On Linux, systemd never limits the stop, so SpaceTerm caps the wait at 90 seconds, systemd's stock default stop timeout. On macOS, the wait matches the LaunchAgent's exit timeout. A slower stop leaves the update unfinished. Choosing Restart Core again completes it after the old SpaceTerm Core exits, without stopping it again; until then recovery refuses. An interrupted Stop dispatch may require finishing the original run through the local service manager before Restart Core can complete it. While a restart may leave the service registration on a Pending Version that never starts, a boot entry runs the previous runtime's recovery helper, which finishes the restart or returns to the previous version under [ADR 0034](adr/0034-confirm-server-update-restarts-and-explain-incompatibility.md).

## Measure terminal latency

Run `mise tasks ls | grep bench:latency` for the latency tasks and `mise run <task> --help` for their options. They measure an installed or running build.

The pixel tasks post keyboard and wheel events and capture the screen with ScreenCaptureKit. The app that runs them, such as Terminal, needs Accessibility and Screen Recording permission in System Settings > Privacy & Security. They need a US keyboard layout and a shell prompt in the focused Pane of the frontmost window. Leave the keyboard, mouse and screen alone until they finish. A pixel task holds an flock on `/tmp/spaceterm-screen.flock`, so a second one waits.

The pixel tasks type commands into the focused Pane and force a steady cursor there. The workload task also splits that Pane to the right and runs `bench:workload` in the new Pane from this checkout's path relative to `~`, on the Pane's host. When a task finishes, or fails while its app is frontmost, it stops those commands, restores the cursor and closes the new Pane. When a failure leaves another app frontmost, the task prints what it left changed.

The workload task reports keystroke-to-pixels p99 with the other Pane idle, then while `bench:workload` draws in it, and the difference. Each miss, an echo not seen within 1 second, counts as 1000 ms in that p99. #670 requires a difference of at most 10 ms. In `scroll` and `partial` modes, the task fails if the workload Pane stops drawing during the measurement.

`bench:latency:protocol` creates a probe Workspace with its own client identity and closes it afterwards. A paired run enrolls a fresh pairing and revokes it afterwards, including after an interrupt; it also withdraws an invitation that no approved claim used. `--owner-host` runs the owner side through SSH on the Machine's computer, which needs this repository at the same commit. Without it, SpaceTerm Core must run on this computer. `--expose ADDRESS` turns on that Machine's Network Access for the run and then restores the previous address and enabled state. When no address was configured before, the probe's address stays configured, disabled. A Network Access change other than widening to all interfaces disconnects every paired client, so the task changes nothing when Network Access is already on at that address. The probe's protocol calls live in [one module](../crates/spaceterm-cli/examples/latency_probe/protocol.rs).

`bench:latency:quic` measures a paired request's round trip over QUIC on loopback, in a release build, without a desktop or installed SpaceTerm Core.

### Loss test

`bench:latency:netem` measures a paired connection to a foreground Development SpaceTerm Core on a Linux owner host, first clean and then with netem loss and delay. Besides key-to-echo and request round trip, it times a typed screenful until its last row arrives and 200-row Scrollback page reads. The impairment applies only to the owner host's traffic to this computer, so only SpaceTerm Core's direction is impaired. The owner host needs passwordless sudo for `tc`. The task removes its qdisc after every impaired cell, also after a failure or an interrupt, and refuses to start while the device already has a `prio` or `netem` qdisc. If a run is killed outright, remove the qdisc by hand with `sudo tc qdisc del dev DEVICE root`.

For example, from the Mac against Penguin:

```sh
mise run bench:latency:netem --owner-host penguin-eth --jail /var/tmp/spaceterm-netem \
  --expose 192.168.1.206:9341 --client-address "$(ipconfig getifaddr en8)" --interface en8 \
  --rounds 2 --output .snap/loss-test
```

`--client-address` must be an address of this computer. `--expose` uses a port of its own, so an installed SpaceTerm Core keeps its listener. The owner host builds SpaceTerm Core and the probe from the same checkout path; `--owner-target` selects its Cargo target directory. `--jail` gives SpaceTerm Core private, disposable state through bwrap, so a Development SpaceTerm Core already running there is left alone. Defaults are 2% loss, 25 ms delay and 300 samples of each measurement per cell. `--output` receives raw results and a percentile table.

The idle task reads per-flow UDP byte counters with `nettop`, so it sees paired QUIC connections but not account-local IPC.

On macOS, remote tasks accept `--interface` with a remote host, and the pixel, idle and protocol tasks take that host as `--route-host`. A task given them refuses to run unless the route to the host uses that interface, and every established TCP connection and connected UDP socket to the host uses an address on it. A paired connection's QUIC socket is a connected UDP socket, so the guard also refuses an app whose socket stayed on another interface. Use them to keep a wired batch on Ethernet.

## Measure CPU and memory

`bench:desktop:macos` measures an installed Preflight or Release app in the ten scenarios of #773, with Accessibility off and on. Its ratio budgets compare with a run of v0.6.8 through `--app reference` on the same Mac with the same settings; the task refuses any other reference. `bench:core` measures a foreground Development SpaceTerm Core built from this checkout and fails when a median exceeds this host's baseline in `mise-tasks/bench/baselines/core/` by more than 10%, or when that baseline is missing or was recorded with other settings, input or hardware. `--record` replaces the baseline and needs every workload and condition; record it on a clean checkout after a change to what the task measures. Both tasks check [the budgets](../mise-tasks/bench/budgets.json), and `mise run <task> --help` describes their options and output.

A foreground Development SpaceTerm Core refuses to start while the account's Development service is installed or has an unfinished update, as `mise run development` does. A service record left after uninstallation does not block it. On Linux with bwrap, `bench:core` gives its SpaceTerm Core private Development state instead.
