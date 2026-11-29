"""Run the manual updater transaction against private bundles and a mock launchd."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / 'src/platform/privileges_scripts/replace_bundle.sh'


class BundleUpdate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.source = self.root / "Source's New.app"
        self.bundle = self.root / "Installed NearDesk.app"
        self.name = 'NearDesk'
        self.bin = self.root / 'commands'
        self.bin.mkdir()
        for app, version in [(self.source, 'new'), (self.bundle, 'old')]:
            macos = app / 'Contents/MacOS'
            macos.mkdir(parents=True)
            (app / 'Contents/Info.plist').write_text(version)
            for exe in [self.name, 'service']:
                (macos / exe).write_text(version)
                (macos / exe).chmod(0o755)
        self.command('ditto', 'test "$1" = --noacl && cp -a "$2" "$3"')
        for name in ['chown', 'chmod', 'plutil']:
            self.command(name, 'exit 0')
        self.command('plist-id', "echo 'org.example.NearDesk'")
        self.command('codesign', """case "$1" in
    -dv) echo TeamIdentifier=EXAMPLE ;;
    -d) echo 'designated => identifier "org.example.NearDesk"' ;;
    --verify) test "$4" = '-R=identifier "org.example.NearDesk"' ;;
    *) exit 1 ;;
esac""")
        self.command('install', 'cp "$7" "$8"')
        self.command('launchctl', """
echo "$1 $2" >> "$LAUNCH_LOG"
case "$1" in
    print) exit 0 ;;
    bootstrap) if [ -f "$FAIL_ONCE" ]; then /bin/rm "$FAIL_ONCE"; exit 1; fi ;;
esac
""")
        # Redirect only Apple's fixed plist directory. The rest of the script,
        # including all rename, recovery and cleanup operations, runs verbatim.
        self.daemon = self.root / 'Library/LaunchDaemons/example_service.plist'
        self.agent = self.root / 'Library/LaunchAgents/example_server.plist'
        for plist in [self.daemon, self.agent]:
            plist.parent.mkdir(parents=True)
            plist.write_text('original')
        self.script = self.root / 'update.sh'
        self.script.write_text(SCRIPT.read_text().replace('/Library/Launch', str(self.root) + '/Library/Launch').replace('/usr/libexec/PlistBuddy', str(self.bin / 'plist-id')))

    def command(self, name, body):
        path = self.bin / name
        path.write_text('#!/bin/sh\n' + body + '\n')
        path.chmod(0o755)

    def update(self, manage=False):
        return subprocess.run(
            ['sh', self.script, self.source, self.bundle, self.name, str(int(manage)),
             'example', '501 502', 'new daemon', 'new agent'],
            env={**os.environ, 'PATH': str(self.bin) + os.pathsep + os.environ['PATH'],
                 'FAIL_ONCE': str(self.root / 'fail-once'), 'LAUNCH_LOG': str(self.root / 'launch.log')},
            capture_output=True, text=True)

    def version(self):
        return (self.bundle / 'Contents/Info.plist').read_text()

    def test_success(self):
        framework = self.source / 'Contents/Frameworks/X.framework'
        framework.mkdir(parents=True)
        (framework / 'A').write_text('library')
        (framework / 'X').symlink_to('A')
        run = self.update(manage=True)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(self.version(), 'new')
        self.assertEqual(self.daemon.read_text().strip(), 'new daemon')
        actions = (self.root / 'launch.log').read_text()
        for uid in [501, 502]:
            self.assertIn(f'bootout gui/{uid}/example_server', actions)
            self.assertIn(f'bootstrap gui/{uid}', actions)

    def test_reject_changed_signature(self):
        self.command('codesign', 'case "$1" in -dv) echo TeamIdentifier=EXAMPLE ;; -d) echo "designated => original" ;; *) exit 1 ;; esac')
        self.assertNotEqual(self.update().returncode, 0)
        self.assertEqual(self.version(), 'old')

    def test_copy_failure(self):
        self.command('ditto', 'exit 1')
        self.assertNotEqual(self.update().returncode, 0)
        self.assertEqual(self.version(), 'old')

    def test_swap_failure(self):
        self.command('mv', 'case "$1" in */new) exit 1 ;; esac\nexec /bin/mv "$@"')
        self.assertNotEqual(self.update().returncode, 0)
        self.assertEqual(self.version(), 'old')

    def test_service_failure_restores_bundle_and_plists(self):
        (self.root / 'fail-once').touch()
        self.assertNotEqual(self.update(manage=True).returncode, 0)
        self.assertEqual(self.version(), 'old')
        self.assertEqual([p.read_text() for p in [self.daemon, self.agent]], ['original', 'original'])

    def test_failed_recovery_preserves_old_copy(self):
        self.command('mv', 'case "$1" in */new|*/previous) exit 1 ;; esac\nexec /bin/mv "$@"')
        self.assertNotEqual(self.update().returncode, 0)
        old = Path(str(self.bundle) + '.neardesk-update/previous/Contents/Info.plist')
        self.assertEqual(old.read_text(), 'old')
        self.assertNotEqual(self.update().returncode, 0)
        self.assertEqual(old.read_text(), 'old')

    def test_no_external_links(self):
        (self.source / 'Contents/MacOS/helper').symlink_to('/bin/sh')
        self.assertNotEqual(self.update().returncode, 0)
        self.assertEqual(self.version(), 'old')


if __name__ == '__main__':
    unittest.main()
