"""Control a selected Windows application through a paired NearDesk connection."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, TimeoutError as Deadline
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from zipfile import ZipFile


def near_desk(peer):
    if os.name == "nt":
        root = Path(os.environ["ProgramFiles"])
    else:
        root = Path("/mnt/c/Program Files")
    return [str(root / "NearDesk/NearDesk.exe"), "--agent", "ssh-run", peer, "windows", "neardesk"]


def install(bundle, client, host, digest, runtime):
    data = bundle.read("desktop.exe")
    sky = bundle.read("opensky.zip")
    if hashlib.sha256(data).hexdigest() != digest or hashlib.sha256(sky).hexdigest() != runtime:
        raise ValueError("Packaged component hash mismatch")
    # Use Node's binary stdin. Console.ReadLine can block on large redirected Windows SSH streams.
    installer = bundle.read("install.ps1")
    script = rf"""
        $ErrorActionPreference='Stop'
        $ProgressPreference='SilentlyContinue'
        if ($env:COMPUTERNAME -ne '{host}') {{ throw 'Wrong computer' }}
        $proc = [Diagnostics.ProcessStartInfo]::new("$env:ProgramFiles\nodejs\node.exe", '-e "process.stdin.pipe(process.stdout)"')
        $proc.UseShellExecute = $false
        $proc.RedirectStandardOutput = $true
        $proc.EnvironmentVariables.Remove('NODE_OPTIONS')
        $proc.EnvironmentVariables.Remove('NODE_COMPILE_CACHE')
        $child = [Diagnostics.Process]::Start($proc)
        $buffer = [IO.MemoryStream]::new()
        $child.StandardOutput.BaseStream.CopyTo($buffer)
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) {{ throw 'Transfer incomplete' }}
        $buffer.Position = 0
        $inputData = [IO.BinaryReader]::new($buffer)
        $code = $inputData.ReadBytes({len(installer)})
        if ([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($code)).Replace('-','') -ne
            '{hashlib.sha256(installer).hexdigest()}') {{ throw 'Installer transfer mismatch' }}
        & ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString($code))) '{digest}' '{runtime}' {len(data)}
    """.encode("utf-16-le")
    command = client + ["powershell.exe", "-NoProfile", "-NonInteractive",
                        "-EncodedCommand", base64.b64encode(script).decode("ascii")]
    payload = installer + data + sky
    completed = subprocess.run(command, input=payload, stdout=subprocess.PIPE, timeout=30, check=True)
    if completed.stdout.strip() != f"verified {host} {digest} {runtime}".encode("ascii"):
        raise ValueError("Missing remote verification")
    print(completed.stdout.decode("ascii").strip())


def main():
    with ZipFile(sys.argv[0]) as bundle:
        target = json.loads(bundle.read("target.json"))
        peer, host, digest, runtime = (target[k] for k in ("peer", "computer", "sha256", "runtime"))
        if (not re.fullmatch("[0-9]{6,16}", peer) or not re.fullmatch("[A-Za-z0-9][A-Za-z0-9-]{0,62}", host)
                or not all(re.fullmatch("[0-9a-f]{64}", h) for h in (digest, runtime))):
            raise ValueError("Invalid target")
        parser = argparse.ArgumentParser(description=f"{__doc__} Target: {host} ({peer}).",
            formatter_class=argparse.RawDescriptionHelpFormatter,
            epilog="""Use the process name without .exe to list windows. Add a window ID to list controls.
Pass a JSON array of steps, e.g. [{"op":"read","id":"CalculatorResults"}].
  [{"op":"status"}]                          foreground, minimized, unlocked, idleSeconds, reason
For an unfamiliar view or unexpected result, check status then inspect an image first.
  {"app":"APP","window":"WINDOW","steps":[{"op":"preview"}]}
Read-only PNG thumbnail of this foreground client area, no rect. For Chromium with a
separate compositor the area can be limited to the central renderer. One request runs
both protection checks and full-size pixel comparison. No desktop fallback. Input up
to 4096 per side, 8 Mi pixels. Output imageSize=[width,height] up to 960x640 and 400000
pixels. Map a thumbnail point (x,y) to rect[0]+x*rect[2]/width, rect[1]+y*rect[3]/height.
Black regions are unavailable. If rejected use a narrower cropVisible. Use fresh control
checks to act and verify the resulting view. No screenshot authorizes input.
  {"app":"APP","window":"WINDOW","rect":[120,180,640,240],"steps":[{"op":"cropInfo"}]}
Read-only geometry, window style and clipped intersections. No pixels or UIA scan.
center is an input hit, intersections are conservative bounds. Check coverage and
reason. A clear area still needs field protection and pixel stability checks.
childInfo.intersections reports clipped child bounds, process relationships, native
parent chain and sampled hits. An unobserved hit does not prove a child is hidden.
Unknown children remain blocked. cropVisible, preview and imageInfo can use a verified Chromium
compositor child (childInfo.d3dCandidate), subject to the other protection checks.
cropInfo.reason describes the ordinary crop, which still excludes foreign children.
  {"app":"APP","window":"WINDOW","rect":[120,180,640,240],"steps":[{"op":"crop"}]}
Standalone read-only PNG in results[0].pngBase64. rect is [x,y,width,height] in physical
screen pixels, not relative to the window. dpi/96 is the window scale. Requires an
unlocked foreground window and an unobstructed region. At most 1280x720 and 400000
pixels. For partial cover use cropVisible with the same rect. It requests a render
from the selected window only and blacks out covered parts. No screen fallback.
Some GPU views may give an empty image. Only opaque windows, including
verified constant alpha 255 without a color key, qualify. Avoid sensitive areas.
Protected fields are masked or the request fails. Two fresh protection checks plus OCR
have a 45s budget. protectionMs measures only the two UIA protection scans.
candidate_limit applies to the window, label_limit to the crop.
Target-only cropVisible, preview and imageInfo can verify a zero-size read-only Chromium
frame edit through UIA and IA2. An unlocated_* rejection means field protection failed.
No image is saved on the host. A crop cannot authorize a click or text input.
  [{"op":"activate","minIdleSeconds":60}]    request foreground once, only if unlocked and idle
  [{"op":"maximize"}]                         only the selected, unlocked, idle foreground window
Use each operation alone. The idle floor and default are 60 seconds. Check foreground and
reason before continuing. Windows can refuse activation. No automatic retry or new window.
foreground_denied means Windows declined the request even if the idle threshold was met.
foreground_not_confirmed means Windows accepted it but the target was not observed in front.
In either case stop and never replay activate. activationRecovery.statusReason preserves the
post-request check. ready only means eligible to request focus. restored records a confirmed
restore before the request. Follow activationRecovery.next and verify with read-only status
on the same window using the original minIdleSeconds. For wait_for_foreground, let the user
bring the window forward normally. For wait_for_idle or wait_for_unlock, wait for that state.
For check_status, recheck once. If still in the background, wait for a normal foreground switch.
  [{"op":"status","waitMs":3000}]
If unlocked, in the background and not minimized, sample again after the delay (0-10000 ms).
This never requests focus. Recheck the returned state and locate the intended page afresh.
For rediscover_window, discard the stale token and confirm the intended window again.
After any switch verify the idle and foreground checks below and locate the target afresh.
For maximize check verified, maximized and beforeClient/afterClient [x,y,width,height].
count=0 for already_maximized. On failure recheck status, never replay the command.
After resizing discard old coordinates and row keys. Read the new view first.
already_foreground only describes window position. Before unattended input, independently
require unlocked=true, foreground=true, minimized=false and idleSeconds >= requiredIdleSeconds.
Also require inputHeld=false. idleRemainingSeconds is only the countdown. After press, scroll,
type or ordinary UIA click, inputObservation on the receipt and same-worker status compares
Windows input ticks. delivery=local_input_observed means the host observed a Windows input tick
change during the bounded check. It is evidence about local injection only and does not confirm
that a remote application accepted the character. delivery=local_input_not_observed or
foreground_changed means focus or permissions need inspection. changed_during_action can include
concurrent human input, changed_since_action means a later sample differs. Never skip the idle check.
Use --include-minimized APP or {"app":"APP","includeMinimized":true} for window discovery.
  [{"op":"focusInfo","name":"Details"}]
  [{"op":"press","name":"Details","snapshot":"<focusInfo snapshot>","text":"shift+tab"}]
For repeated links or buttons, verify the actual Chromium keyboard focus and physical hit.
No name search. Check the returned type and rect. The next request on the same --stdio
connection within 50s can send tab or shift+tab once. Both steps require 60s idle.
verified on press confirms a stable focus change within the same renderer only. Inspect
the destination independently. Never replay on focus_unconfirmed, timeout or disconnect.
  [{"op":"controls","name":"Refresh"}]        bounded OpenSky foreground map, optional exact name
  [{"op":"click","name":"Refresh","control":"<control>"}] recheck and invoke this button
OpenSky controls can be partial. For repeated data rows, use rows and the row/key pair.
  [{"op":"rows","offset":-10}]                 last 10 visible lines
  [{"op":"rows","text":"Invoice","limit":20}] filter by substring, then page
For fresh rows, cells[].document indexes documents[] by its one-based index (0 unknown,
-1 merged across scopes). rect is physical. center=renderer_hit means the native renderer
was under that document's center only. hidden, other_child, disabled, covered or unknown
cannot confirm the view. Multiple documents can share a renderer. Neither cached hints
nor keyboard focus prove the selected tab. documentState summarizes that scan only.
none, hidden_only, unconfirmed, multiple_hits and truncated cannot identify a page.
Even center_hit is only a hint. Verify a unique live label with hitInfo.
  [{"op":"viewRows","text":"Details"}]
For overlapping Chromium tabs check status.view first. hiddenByParent counts hidden
renderers whose own visibility flag remains set. Hidden renderers block image capture
when no visible renderer proves the compositor binding, even with matching D3D styles.
renderer_hit allows a fresh viewRows lookup on the unlocked foreground page. Use text,
offset and limit as for rows, one request at a time, no snapshot. verified confirms only
the renderer and single document scope. Check a page-specific label and the actual hit.
  [{"op":"viewRows","waitMs":3000,"expect":"Page heading","text":"Details"}]
For read-only recovery, waitMs (0-10000, default 0) waits for a visible renderer and
its document, never for text. The optional exact expect must identify one visible
cell before filtering. Either option requires stable input and unobstructed result
cells and landmark. Verify the intended label even when the filtered rows are empty.
Discard old rows. On verified=false inspect reason and nextCheck. For renderer_hidden
or no_renderer, status.view.sessionDisplay reports on, dim, off or unknown. If off,
wait for display return. Otherwise wait for a visible renderer or document. Recheck
status and read the intended page again. No wake, reload, activation or tab selection.
Toolbar rows and even hidden documents in ordinary rows cannot confirm page state.
  [{"op":"observeRows","expect":"Page heading","text":"Item A"}]
Standalone read-only Chromium observation, including an uncovered part of a background
window. Requires the exact window, an unlocked desktop, no change of foreground or input,
a unique exact page label and a nonempty substring. Optional waitMs as for viewRows.
Returns at most 20 matching lines without action keys. Another window covering the
landmark or any selected cell blocks the result. This does not detect every in-page
overlay. No click, activation, refresh or tab switch.
verified confirms the local UIA observation only. serverFreshness stays unknown even
when local text changes. For renderer_provider_mismatch inspect providerIssue. Ordinary
rows can supply hints only. Never substitute a notification for the main window.
  [{"op":"hitInfo","row":"v.<row>","key":"<key>","name":"Details"}]
  [{"op":"click","row":"v.<row>","key":"<key>","name":"Details"}]
Copy the entire returned row (including v.), key and exact name for hitInfo and click.
Check pointMatched and anchorRenderer=renderer_hit. A visible Chromium draft Text also
accepts this row and key for draftPrefix and continueDraft with expect instead of name.
Click requires 60s idle, rechecks the live view and calls Invoke once. Verify the outcome
separately. Never repeat a sent action. Stop on unverified scope or center_* failures.
Never substitute a similar link or a background document. Draft uses ordinary rows.
  [{"op":"fileRows","text":"report.zip|plan.pdf"}]
Read only, in the foreground. Supply 1-16 distinct complete data filenames separated by |.
Exact, case-sensitive UIA matches only. counts and rows[].index follow the input order
(zero-based). Rows have screen rect and recognized size/time/status fields, no names or
action keys. Check reason, ambiguous, truncated, protectedRows and unconfirmedRows.
Counts exclude ambiguous or blocked rows. diagnostics lists fixed protection categories
without hidden field values. metadataWithheld=true means that only the
file position is confirmed. A visible entry does not prove its contents.
  [{"op":"read","row":"<row>","name":"Open"}] exact visible label within a row
  [{"op":"click","row":"<row>","key":"2.3"}]  invoke the verified control
  [{"op":"scroll","row":"<row>","key":"2.3","text":"down"}]
  [{"op":"read","row":"<row>","key":"<key>","type":"CheckBox"}]
  [{"op":"toggle","row":"<row>","key":"<key>","type":"CheckBox","expect":"Off","text":"On"}]
Unnamed checkboxes are included. Toggle alone, only when the known state must change.
  [{"op":"hover","row":"<row>","key":"<key>","name":"More","waitMs":650}]
  [{"op":"clickMenu","snapshot":"<snapshot>","row":"<item row>","key":"<item key>","name":"Details"}]
Use hover alone. The unlocked foreground window must be idle for at least 60 seconds.
The remote pointer stays over the trigger. Inspect verified and items. To select one,
use clickMenu as the next standalone request on the same --stdio connection within 50s.
Only newly visible in-window menus or groups of links qualify. No automatic retry.
Verified invokable links use UIA Invoke once, keeping the pointer over the trigger.
For an unnamed Chromium image, inspect preview or cropVisible, then take fresh rows.
  {"app":"APP","window":"WINDOW","rect":[150,200,132,22],"region":[{"row":"R1","key":"K1","name":"Above"},{"row":"R2","key":"K2","name":"Below"}],"steps":[{"op":"imageInfo"}]}
  {"app":"APP","window":"WINDOW","steps":[{"op":"clickImage","snapshot":"RECEIPT"}]}
Use a tight physical screen rect around the entire graphic, including a small margin
for thin images (24x16 to 640x400). Center the rect inside the graphic. Use unique
Text anchors above and below in the same container. Only a native dialog may omit
the lower anchor. Both requests require the unlocked foreground window and 60s idle.
Check results[0].crop.pngBase64, imageRect, binding and verified before spending its
snapshot once as the next request on the same --stdio connection. Recheck must finish
within 50s. Only a matching Chromium graphic, anchors, window and unchanged pixels
permit one widget click. count=1 means sent only. Inspect the new view. Do not replay.
  {"app":"APP","window":"WINDOW","region":[{"row":"R1","key":"K1","name":"Title"},{"row":"R2","key":"K2","name":"Footer"}],"steps":[{"op":"regionText","text":"Upload"}]}
  [{"op":"clickRegionText","snapshot":"RECEIPT","text":"Complete label from items[].name"}]
Search by phrase between two visible boundaries, or within a single anchor's dialog.
Only this region must be unobstructed. Full-window findText still needs a clear window.
Use the complete returned label including spaces for one click as the next request on
the same connection within 50s. A changed or ambiguous region stops the operation.
For an existing foreground Windows Open picker, window is the original owner's token:
  {"app":"APP","window":"OWNER","dialog":"DIALOG","steps":[{"op":"fileDialogInfo"}]}
Read-only relationship flags, no paths. Use explicit tokens for a separate picker
process. Requires native ownership or a unique, same-image direct child without an owner.
  {"app":"APP","window":"OWNER","steps":[{"op":"fileDialog"}]}
  {"app":"APP","window":"OWNER","dialog":"DIALOG","steps":[{"op":"fileName","expect":"","text":"D:\\\\test.zip"}]}
  {"app":"APP","window":"OWNER","dialog":"DIALOG","steps":[{"op":"confirmFile","snapshot":"RECEIPT","expect":"D:\\\\test.zip"}]}
Use the dialog returned by fileDialog. fileName requires one empty Edit (1148) and an
existing local data file (zip/rar/7z, pdf/csv/txt, png/jpg/jpeg/webp, docx/xlsx/pptx).
Verify value before explicitly confirming, which may
start an upload. Requires 60s idle. The receipt is one-use, next request on the same
connection within 50s. fileDialog with dialog and exact expect can recheck an already
filled path without writing. A click receipt does not verify application acceptance.
Optional top-level sha256 with fileName or an exact fileDialog recheck binds the file
to a known digest. It is checked again before confirmFile. To observe a short notice,
add text (1-8 phrases, 2-64 characters each, separated by |) and waitMs (100-8000) to
confirmFile. The listener excludes existing labels and reports up to 16 new notices
with elapsed ms over the full interval. A null notice means no matching event was observed.
  [{"op":"waitNotice","text":"success|error","waitMs":2500}]
Listen for new visible messages in the selected foreground window. No history.
waitNotice and filtered confirmFile optionally take the same top-level region for
up to 3 local OCR frames. Check frames and notices[].via. No screenshot is returned.
  {"steps":[{"op":"verifyFile","text":"D:\\\\test.zip","expect":"<sha256>"}]}
Compares only the named file on the remote disk. No file content or digest is returned.
  [{"op":"editorInfo","row":"<row>","key":"<key>","name":"Placeholder"}]
  [{"op":"hitInfo","name":"Details"},{"op":"editorInfo","name":"Placeholder"}]
Read only. Group up to 16 hitInfo/editorInfo probes in one live scan. Omit both row and key
only for a unique exact label. hitInfo checks its center, selected is null if unsupported.
Check stage, reason, hitType, binding, pointMatched, rendererComparison and recheckReason.
anchorRenderer/hitRenderer classify the same physical point. initialMismatch indicates a
single extra read-only probe before binding. On needsFreshRows discard stale locators.
Use status and a protected crop to confirm the view. Never replay an action on a mismatch.
No focus or input. rendererComparison=not_checked means the comparison did not run.
display.scan and display.sinceRows compare physical geometry during this probe and
against a recent rows snapshot on this connection. Unknown means no usable baseline.
Confirm a tab switch by checking a label unique to the new view. Draft always needs
the confirmed row and key, and repeats live checks. No editor contents are returned.
ia2_candidate identifies a generated placeholder in an editable Chromium field even
when the UIA proxy exposes only Custom. This path requires at least 60s idle.
Overlapping renderers require both renderer.anchorMatched and renderer.pointMatched.
For differing UIA proxies, binding=ia2_editor requires two native hits on the same
empty editor. rect and renderer.editorRect describe the placeholder and field, in
screen pixels. renderer.focused is a read-only observation, rechecked on input.
renderer.nativeFocus reports the native keyboard target relation and rejection reason.
Chromium accepts its own widget or renderer only. A different view, missing focus, a busy GUI or
a changed receiver stops the operation. No handles or editor contents are returned.
  [{"op":"focusDraft","row":"<row>","key":"<key>","name":"Placeholder","expect":""}]
Optional standalone IA2 or Chromium UIA focus check. No text accepted. May expand the editor. Confirm
verified, focused, empty and written=false. Use editorInfo again for fresh row/key
before drafting. IA2 stage=... identifies the failed pre-input check without content.
On a confirmed pre-input rejection, focusDraft and draft keep ok=false and may return
top-level draftRecovery. phase is before_focus, focus or after_focus. expanded=true
means this attempt observed vertical growth and the same translated placeholder.
false means unchanged size during the check (possibly already expanded), null unknown.
written=false covers this request only. It says nothing about existing content or focus.
For needsFreshRows discard old keys, read fresh rows and check editorInfo and emptiness
again. Do not replay input. No recovery hint is issued after a text delivery attempt.
  [{"op":"draft","row":"<row>","key":"<key>","name":"Placeholder","expect":"","text":"Hello 9950!"}]
Use draft alone via --stdio. Select an exact visible placeholder inside one writable
editor in an unlocked foreground window. Only empty editors accept single-line text.
Chromium text editors require 60s idle, a verified renderer, an editable selection
and a confirmed empty field. Focus may expand the editor vertically around a fixed
edge. Each character is read back before continuing. Partial input may remain
on error. It never presses Enter or clicks Submit. Success requires verified=true and the exact
value from that same editor. If incomplete, inspect before continuing. Do not replay.
  [{"op":"draftPrefix","row":"R","key":"K","expect":"Hello"}]
  [{"op":"continueDraft","row":"R","key":"K","expect":"Hello","text":"Hello 9950!","snapshot":"RECEIPT"}]
Use the row/key of the actual visible draft Text, with no name field. draftPrefix is
read-only and checks the entire current value, focus, selection and end caret. If the
center is covered it can bind another visible point inside that Text. The returned
anchorPoint is fixed for this receipt and is never clicked. A failed native binding
can include results[0].native with fixed classifications only. No receipt on error. After
verified=true use its snapshot once in the next request on this same connection within
50 seconds. Send the complete longer text. Only the suffix is typed. Requires one
plain text run in a focused Chromium UIA or IA2 editor, with 60s idle and no change in user input.
For Edge, use a fresh viewRows (or rows) and the actual Text cell, including all soft-wrapped
lines. Supply the exact existing draft in expect. For Chromium UIA require via=Chromium,
caretAtEnd=true, and matchedUtf16 equal to the expected UTF-16 length. The same live document,
renderer, editor, text node, native receiver and end caret must remain verified. No refocus.
On a refused check stop and inspect the current draft. Never clear or retype it.
Soft wrapping may grow the same editor around a fixed top or bottom edge. It must
still match the pinned point, text, caret, focus and row. Never infer the current
draft from lastVerifiedUtf16 alone. On readback_timeout the one-shot receipt is spent.
When binding=stable, focusedValue and uia compare the observed text to the previous
or expected value. A late match never resumes typing automatically.
Use next as the next offset until null. The default rows limit is 40, maximum 200.
On the same --stdio connection, reuse the returned snapshot for up to 50 seconds:
  [{"op":"rows","snapshot":"<snapshot>","text":"Invoice","offset":0}]
Omit snapshot for live data. A single read by row on the same connection can recheck just
its subtree (scope=subtree). Click and scroll always recheck the entire live row.
For repeated reads on large grouped pages, select stable, unique record labels from fresh rows.
On the same --stdio connection send only 1-4 refreshRows steps for distinct rows, no snapshot:
  [{"op":"refreshRows","row":"<row>","key":"<label key>"},{"op":"refreshRows","row":"<other row>","key":"<other key>"}]
Requires an unlocked foreground window. Optional name must match exactly. Use results[0].rows
in request order only if verified=true. scope=subtree rereads the bound containers and checks
visible cells. Checks for duplicates outside them require a full scan. A changed row triggers
one live window scan (scope=window). Use the returned row IDs next time. Local reads do not
extend the original 50 s snapshot or update its other rows. On verified=false check reason,
then locate again with fresh rows. Prefer rows for small or flat pages and rows over 16 cells.
On failure needsFreshRows=true. Read rows without snapshot and select again. Do not replay
an action. failedStepIndex indexes the requested steps and failedCellIndex indexes that
row's cells in returned order (both zero-based, null if unknown). For point_mismatch,
detail is unavailable, unbound_image, role_mismatch, bounds_mismatch, label_mismatch or
identity_or_state_mismatch. These codes never authorize using an unverified row.
For a hyperlink with a centered image, image_changed, image_mismatch or image_parent_mismatch
means the same passive image and parent link could not be confirmed. No rows are returned.
  [{"op":"waitChanges","snapshot":"<snapshot>","waitMs":1000,"text":"Invoice"}]
  [{"op":"click","row":"<row>","key":"2.3"},{"op":"waitChanges","expect":"Ready"}]
Use waitChanges last. Without a snapshot it takes a live baseline before the batch.
A snapshot is allowed only for a standalone wait. Wait 0-10000 ms (default 1500, 0 to
compare immediately), plus UIA read time. Events are hints. Check verified in the final
result: any filtered change, or an exact expect label in a new/changed row if requested.
rows contains new/changed rows. removed lists old row IDs. Both use limit. If truncated,
page the new snapshot. Never repeat an action because verification was inconclusive.
Each cell has a UIA child path (key) and screen rect [left, top, width, height].
Use the returned row with name, optional type, or key. Refresh rows after changes.
Use inspect with a nonnegative offset and limit for legacy controls (default 80).
Other operations include select, toggle, set, focus, findText, clickText, type, press, scroll.
Use id or exact name for controls, text for OCR, expect before replacing a value.
  {"open":"jlc-assistant"}
NearDesk can start the pinned, installed Windows 5.1.26 build once after 60s idle.
No paths or arguments accepted. already_running means count=0. discoverableWindows includes
minimized windows. Zero can mean tray-only. This operation does not restore a tray icon.
verified only confirms
the launched process held the foreground at that instant. Check window discovery and
status before proceeding. If uncertain, do not repeat the launch.
OpenSky uses text for focused typing, navigation keys (ctrl+a, tab, end) and scroll (up/down).
Use --stdio for private input. If a connection fails, check the result before retrying.""")
        parser.add_argument("--version", action="version", version=(
            f"NearDesk Desktop Rows v9.27 | OpenSky {target['opensky_version']} ({target['opensky'][:12]}) | "
            f"target {host} | worker {digest[:12]}"))
        mode = parser.add_mutually_exclusive_group()
        mode.add_argument("--install", action="store_true", help="install and verify the paired worker and OpenSky CLI on D:")
        mode.add_argument("--open", metavar="APP", help='launch calculator, notepad, files, settings, edge, word, excel or vscode via OpenSky, or pinned jlc-assistant via NearDesk')
        mode.add_argument("--stdio", action="store_true", help='one JSON batch per line, e.g. {"app":"CalculatorApp"} or {"open":"calculator"}. Stops on error.')
        mode.add_argument("--verify-file", nargs=2, metavar=("LOCAL", "REMOTE"), help="compare SHA-256 of a local file and the exact remote data file without transferring them")
        mode.add_argument("--include-minimized", action="store_true", help="include minimized windows when listing an app")
        parser.add_argument("app", nargs="?")
        parser.add_argument("window", nargs="?")
        parser.add_argument("steps", nargs="?")
        args = parser.parse_args()
        if (args.install or args.stdio or args.open is not None or args.verify_file) and args.app:
            parser.error("Use one mode at a time")
        if args.include_minimized and (not args.app or args.window):
            parser.error("Use --include-minimized with just the process name")
        client = near_desk(peer)
        if args.install:
            install(bundle, client, host, digest, runtime)
            return 0
        if not args.stdio and not args.app and args.open is None and not args.verify_file:
            parser.print_help()
            return 0
    command = client + [rf"D:\NearDesk-Tools\Desktop-{digest}.exe", "--bridge", host, digest, runtime]
    if args.verify_file:
        local, remote = args.verify_file
        path = Path(local)
        if not path.is_file() or path.is_symlink():
            raise ValueError("Expected one local regular file")
        sha = hashlib.sha256()
        with path.open("rb") as stream:
            before = os.fstat(stream.fileno())
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                sha.update(chunk)
            after = os.fstat(stream.fileno())
        if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
            raise ValueError("Local file changed during verification")
        return run(command, host, [{"steps": [{"op": "verifyFile", "text": remote, "expect": sha.hexdigest()}]}], verify=True)
    request = {"open": args.open} if args.open is not None else {"app": args.app}
    if args.include_minimized:
        request["includeMinimized"] = True
    if args.window:
        request.update(window=args.window, steps=json.loads(args.steps) if args.steps else [{"op": "inspect"}])
    requests = (json.loads(line) for line in sys.stdin.buffer) if args.stdio else [request]
    return run(command, host, requests)


def close(session, abort=False):
    if session is None:
        return
    with session:
        if abort and session.poll() is None:
            session.kill()
            return  # A local kill does not tell us the remote exit status.
        try:
            session.stdin.close()
        except OSError:
            pass  # A broken pipe can still have a useful SSH exit status.
        try:
            return session.wait(timeout=5)
        except subprocess.TimeoutExpired:
            session.kill()
            return None


def exchange(session, payload):
    session.stdin.write(payload)
    session.stdin.flush()
    return session.stdout.readline()


def response_timeout(request):
    # Allow for launching the interactive worker (15s), its bounded UIA budget
    # (45s for one scan, 90s for multiple scans), and 5s for the SSH transport.
    steps = request.get("steps") if isinstance(request, dict) else None
    if isinstance(steps, list) and len(steps) == 1 and isinstance(steps[0], dict) and steps[0].get("op") in ("crop", "cropVisible", "preview"):
        return 65
    if (isinstance(steps, list) and len(steps) == 1 and isinstance(steps[0], dict)
            and steps[0].get("op") == "status" and steps[0].get("waitMs")):
        return 45
    if isinstance(steps, list) and any(isinstance(s, dict) and s.get("op") in ("waitChanges", "hover") for s in steps):
        return 120  # 90s for captures, up to 10s for events, plus startup and transport.
    if isinstance(steps, list) and any(isinstance(s, dict) and (
            s.get("op") in ("inspect", "verifyFile", "confirmFile", "waitNotice", "regionText", "clickRegionText", "imageInfo", "clickImage", "fileRows",
                            "hitInfo", "editorInfo", "draftPrefix", "continueDraft", "refreshRows", "viewRows", "observeRows", "focus") or
            request.get("sha256") is not None or s.get("row") is not None or
            (s.get("op") == "rows" and s.get("snapshot") is None)) for s in steps):
        return 110
    return 35


def run(command, host, requests, verify=False):
    session = None
    started = last = 0
    with ThreadPoolExecutor(max_workers=1) as io:
        try:
            for request in requests:
                payload = (json.dumps(request, ensure_ascii=False) + "\n").encode("utf-8")
                if len(payload) > 16384:
                    raise ValueError("Request exceeds 16 KiB")
                # Renew only between acknowledged requests. Never replay a possibly applied action.
                now = time.monotonic()
                timeout = response_timeout(request)
                reused = session is not None and now - last <= 55 and now - started + timeout <= 300
                if not reused:
                    close(session)
                    session = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                               stderr=subprocess.DEVNULL)
                    started = now
                try:
                    line = io.submit(exchange, session, payload).result(timeout=timeout)
                    if not line.endswith(b"\n"):
                        raise EOFError
                    reply = json.loads(line)
                    if (not isinstance(reply, dict) or not isinstance(reply.get("ok"), bool) or
                            not isinstance(reply.get("host"), str) or reply["host"].casefold() != host.casefold()):
                        raise ValueError
                except (Deadline, EOFError, OSError, ValueError) as exc:
                    elapsed = int((time.monotonic() - now) * 1000)
                    reason = "timeout" if isinstance(exc, Deadline) else "eof" if isinstance(exc, EOFError) else (
                        "disconnected" if isinstance(exc, OSError) else "invalid_reply")
                    code = close(session, abort=reason == "timeout")
                    session = None
                    raise ValueError(f"No confirmed response ({reason}, sshExit={code if code is not None else 'unknown'}, "
                                     f"elapsedMs={elapsed}, reused={str(reused).lower()}). "
                                     "Unknown outcome. Do not replay.") from None
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
                if reply.get("ok") is not True:
                    return 2
                if verify and (len(reply.get("results", [])) != 1 or reply["results"][0].get("verified") is not True):
                    return 3
                last = time.monotonic()
        finally:
            close(session)
        return session.returncode if session is not None else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except subprocess.TimeoutExpired:
        sys.exit("Timed out. Check the remote result before retrying.")
    except subprocess.CalledProcessError as exc:
        sys.exit(f"Installation failed with exit code {exc.returncode}.")
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
