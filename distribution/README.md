# nearDesk Windows public distribution

The public distribution installs the `NearDesk` identity. Its service, configuration,
URI handler, update recovery task and installation directory belong to a single
canonical installation. Windows x64 setup manages the registered `NearDesk` installation.
`NearDeskTest` and upstream RustDesk use their own installers and uninstallers.

## Release inputs

- Build the Rust library with `hwcodec,vram,flutter`, the release version in
  `NEARDESK_RELEASE_VERSION`, and
  `NEARDESK_UPDATE_BASE_URL=https://119.45.50.106/neardesk/updates/stable`.
- Build Flutter with the workspace's pinned Flutter 3.24.5 toolchain. The payload
  executable must be `NearDesk.exe`, accompanied by `neardesk.dll` and the complete
  Flutter runtime/plugins/assets. Reusing a previous Flutter payload is valid only
  when its source and asset inputs have not changed; verify its signed file inventory.
- Build `neardesk-update-host` from `libs/neardesk-update` in release mode and add it
  to the payload as `neardesk-update-host.exe`.
- Use the workspace's `工具/update-server/publish.py` to generate a complete signed
  host release. Keep the signing private key outside the payload. Copy the resulting
  envelope to `update-manifest.json` **after** generating the release, avoiding a
  self-referential inventory.
- Use `libs/portable/generate.py` to pack that directory with `NearDesk.exe` as its
  startup executable. Build the wrapper with the same release version. Its final
  filename ends in `-install.exe`, making a double-click open the installation UI.

## First installation

The signed baseline opts this bundle into managed installation. Installers without
that baseline retain their existing behavior. Public installation uses the canonical Program Files\NearDesk directory.
When it is already managed, the installer stages the signed bundle in a protected
directory and queues the same recoverable update transaction as the application.
The installer starts the existing SYSTEM recovery task and waits for its verified
startup and request-lease release; an elevated user process cannot inspect the
system service's loaded library for that health check.
An older or conflicting release cannot overwrite a newer installation; reinstalling
the identical release repairs the installation metadata and the NearDesk uninstall entry.

The native Windows installer copies the files and verifies the signed inventory,
sets the admission marker, registers the service and invokes the bundled helper.
The helper verifies the protected installation, installs an independent SYSTEM
recovery task, enrolls the baseline and waits for the service's sustained startup
heartbeat. Only then does it write `bootstrap-install.json` and report success.
Interrupted enrollment retains admission/recovery markers; a partial install is
not reported as ready. Uninstall removes the identity's recovery task.

The helper's initial setup script is compiled into its executable. No downloaded
PowerShell script or persistent execution-policy change is required. The release
manifest signature is distinct from Windows Authenticode signing of the installer.

## Publish an already signed release

From the `nearDesk` repository in WSL, publish a version already staged under
workspace `dist/release-<version>/`:

```bash
python3 distribution/publish_stable.py 1.5.154
```

The script resolves the release relative to this workspace, uses
`ubuntu@119.45.50.106`, and publishes to `/srv/neardesk/updates/stable` with public
verification at `https://119.45.50.106/neardesk/updates/stable`. An explicit signed
release directory is also accepted. It reuses `工具/update-server/deploy.py` for
signature verification, missing-object upload, atomic manifest replacement and
complete HTTPS/Range verification. It does not rebuild or sign the release.

SSH identity selection is automatic, in this order:

1. `--identity /existing/key/path`.
2. `NEARDESK_PUBLISH_IDENTITY`, then `WEBOTA_CLOUD_SSH_KEY` from the environment.
3. The existing WebOTA deployment identity:
   `~/projects/aifpv-workspace/protected/app-repo/main/WebOTA/local-secrets/ssh-backups/id_ed25519.webota-cloud.backup`.

The default comes from WebOTA's `scripts/deploy_admin_test_dashboard.sh`.
Its `local-secrets` path resolves into the protected secrets store. The script
passes that existing path to OpenSSH; it does not copy or display private-key
contents, source `secrets.env`, or change SSH host-key verification. Agents on this
development host do not need to ask the user for a key path or substitute `<key>`.

To check authentication and destination access without publishing:

```bash
python3 distribution/publish_stable.py 1.5.154 --check
```

`--check` reports the local release identity and current server version. Signature,
object and public download verification remain part of actual publication. Use
this read-only mode when validating publication tooling itself.

Successful publication exits zero and prints a JSON receipt with `committed: true`
and `http_verified: true`. If the server committed but public verification failed,
the receipt preserves `committed: true` and the command fails. Retry the same signed
directory after resolving the reported error; do not sign again or increment the
sequence merely to retry. A server with a newer sequence rejects the older release.

Publishing the feed and installing clients are separate results. After a requested
publication, verify each intended client's installed version and live runtime
receipt; automatic installation waits for the client's idle policy. Download-page
and installer publication use the existing `工具/update-server/deliver_windows.py`
workflow when those deliverables are also requested.

## Publication and acceptance

The download page template is `site/index.html`; replace all `{{...}}` tokens from
verified installer metadata. Upload and hash-check the immutable installer and its
SHA-256 file before replacing `/srv/neardesk/index.html`. The HTTPS nginx fragment is
maintained at workspace `工具/update-server/nginx-locations.conf`.

Public feed: `/neardesk/updates/stable`. The prior `/neardesk/updates` feed belongs to
NearDeskTest and must not receive the public identity's payload. Preserve its routes.

Acceptance requires an actual fresh installation, a matching signed file inventory,
running service, startup receipt, recovery task and successful server registration.
An open signaling port alone does not prove remote desktop connectivity. Test the
actual connection across networks, inspect its peer endpoints and rule out Tailscale
or other overlay/LAN routes before claiming a public direct connection.

The product uses signaling plus direct connections; it has no session relay fallback.
Network restrictions may prevent connection. Do not advertise universal connectivity.


## Availability belongs to NearDesk

The formal Windows application manages its own availability. It starts at boot and
logon, uses Windows failure recovery, and asks the existing signed recovery task to
repair a stopped or missing registration. A missing or stopped installation is
verified against its committed signed inventory before launch. Update requests and
recovery share the existing request lease; maintenance does not start a partial update.
Uninstalling the application removes the recovery task before stopping the app.

The main window reports starting, connecting, ready to connect, or connection
unavailable/retrying. It does not expose Windows service start/stop controls. A running
process alone does not make the main window report network readiness. The formal
NearDesk executable cannot inherit a test identity from an old Explorer/SCM environment.
Other executable identities retain their existing behavior.

A committed host update also refreshes the independent recovery executable from its
signed payload after the old updater releases its lease. The original bootstrap task
receipt describes initial enrollment; current runtime verification compares the actual
helper hash with the committed release.
