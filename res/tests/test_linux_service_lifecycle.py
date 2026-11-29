"""Run the shipped package hooks with temporary absolute paths and fake systemd."""
import ast
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

RES = Path(__file__).resolve().parents[1]
HELPER = '/usr/share/rustdesk/files/linux-service-lifecycle'
UNIT = 'rustdesk.service'


class PackageHooks(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.files = self.root / 'usr/share/rustdesk/files'
        self.files.mkdir(parents=True)
        self.etc = self.root / 'etc/systemd/system'
        self.etc.mkdir(parents=True)
        (self.root / 'run/systemd/system').mkdir(parents=True)
        (self.root / 'usr/bin').mkdir(parents=True)
        self.vendor = self.root / 'usr/lib/systemd/system' / UNIT
        self.vendor.parent.mkdir(parents=True)
        self.vendor.write_bytes((RES / UNIT).read_bytes())
        self.log = self.root / 'calls'
        self.log.touch()
        self.env = dict(os.environ, PATH=f"{self.root}/usr/bin:/usr/bin:/bin",
                        CALLS=str(self.log), ACTIVE='0')
        for name in ('systemctl', 'deb-systemd-helper', 'deb-systemd-invoke',
                     'update-desktop-database'):
            mock = self.root / 'usr/bin' / name
            mock.write_text('#!/bin/sh\necho "${0##*/} $*" >> "$CALLS"\n'
                            'if [ "$1" = is-active ]; then [ "$ACTIVE" = 1 ]; fi\n')
            mock.chmod(0o755)
        helper = self.files / 'linux-service-lifecycle'
        helper.write_text(self.redirect((RES / 'linux-service-lifecycle').read_text()))
        helper.chmod(0o755)
        for name in ('rustdesk.desktop', 'rustdesk-link.desktop'):
            (self.files / name).write_bytes((RES / name).read_bytes())
        self.over = self.etc / UNIT

    def redirect(self, script):
        return re.sub(r'(?<!\w)/(usr|etc|run|root)/', str(self.root) + r'/\1/', script)

    def hook(self, package, action, *args):
        self.log.write_text('')
        if package == 'deb':
            body = (RES / 'DEBIAN' / action).read_text()
        elif package == 'pacman':
            body = (RES / 'pacman_install').read_text() + f'\n{action} "$@"'
        else:
            spec = (RES / package).read_text()
            body = re.search(r'^%' + action + r'\n(.*?)(?=^%|\Z)', spec,
                             re.S | re.M).group(1)
        subprocess.run(['/bin/sh', '-ec', self.redirect(body), 'fixture', *args],
                       env=self.env, check=True)
        return [line.strip() for line in self.log.read_text().splitlines()]

    def phases(self):
        yield 'deb', ('postinst', 'configure'), ('postinst', 'configure', '1.0'), ('prerm', 'remove')
        yield 'pacman', ('post_install',), ('post_upgrade',), ('pre_remove',)
        for spec in sorted(RES.glob('rpm*.spec')):
            yield spec.name, ('post', '1'), ('post', '2'), ('preun', '0')

    def test_install_upgrade_remove_preserve_service_state(self):
        for package, install, upgrade, remove in self.phases():
            with self.subTest(package=package):
                control = 'deb-systemd-helper' if package == 'deb' else 'systemctl'
                service = 'deb-systemd-invoke' if package == 'deb' else 'systemctl'
                calls = self.hook(package, *install)
                self.assertIn(f'{control} enable {UNIT}', calls)
                self.assertIn(f'{service} start {UNIT}', calls)
                self.env['ACTIVE'] = '0'
                calls = self.hook(package, *upgrade)
                self.assertFalse(any(re.search(r' (start|restart|try-restart|enable|disable|stop) ', c) for c in calls))
                self.env['ACTIVE'] = '1'
                calls = self.hook(package, *upgrade)
                restart = 'restart' if package == 'deb' else 'try-restart'
                self.assertIn(f'{service} {restart} {UNIT}', calls)
                self.assertNotIn(f'{control} enable {UNIT}', calls)
                calls = self.hook(package, *remove)
                self.assertIn(f'{service} stop {UNIT}', calls)
                self.assertIn(f'{control} disable {UNIT}', calls)

    def test_admin_overrides_and_masks_survive_every_hook(self):
        for mask in ('file', 'permanent', 'runtime'):
            path = self.root / 'run/systemd/system' / UNIT if mask == 'runtime' else self.over
            if mask == 'file':
                path.write_text('[Service]\nExecStart=/opt/local/host\n')
            else:
                path.symlink_to('/dev/null')
            for package, *phases in self.phases():
                for phase in phases:
                    with self.subTest(package=package, mask=mask, phase=phase):
                        self.env['ACTIVE'] = '1'
                        calls = self.hook(package, *phase)
                        self.assertFalse(any(re.search(r' (start|restart|try-restart|enable|disable|stop) ', c) for c in calls))
                        if mask == 'file':
                            self.assertIn('ExecStart=/opt/local/host', path.read_text())
                        else:
                            self.assertEqual(os.readlink(path), '/dev/null')
            path.unlink()

    def test_upgrade_migrates_only_the_old_stock_unit_and_preserves_enabled_link(self):
        legacy = (RES / UNIT).read_text().replace(
            '# Children launched by the service belong to its systemd control group.\nKillMode=control-group',
            '# kill --tray and --server both\nExecStop=pkill -f "rustdesk --"\n'
            '# below two lines do not work, have to use above one line\n'
            '#ExecStop=pkill -f "rustdesk --tray"\n#ExecStop=pkill -f "rustdesk --server"\n'
            'PIDFile=/run/rustdesk.pid\nKillMode=mixed')
        self.over.write_text(legacy)
        wants = self.etc / 'multi-user.target.wants' / UNIT
        wants.parent.mkdir()
        wants.symlink_to('../' + UNIT)
        self.hook('pacman', 'post_upgrade')
        self.assertFalse(self.over.exists())
        self.assertEqual(wants.resolve(strict=True), self.vendor)

    def test_old_version_upgrade_callbacks_and_debian_purge(self):
        data = self.root / 'root/.config/rustdesk/RustDesk.toml'
        data.parent.mkdir(parents=True)
        data.write_text('user preferences')
        for spec in RES.glob('rpm*.spec'):
            self.assertEqual(self.hook(spec.name, 'preun', '1'), [])
            self.assertEqual(self.hook(spec.name, 'postun', '1'), [])
        self.assertEqual(self.hook('deb', 'prerm', 'upgrade'), [])
        self.hook('deb', 'postrm', 'purge')
        self.assertEqual(data.read_text(), 'user preferences')

    def test_vendor_payload_and_helper_are_staged_by_all_package_formats(self):
        source = self.root / 'source'
        source.mkdir()
        (source / 'res').symlink_to(RES, target_is_directory=True)
        for fixture in ('target/release/rustdesk', 'libsciter-gtk.so',
                        'flutter/build/linux/x64/release/bundle/rustdesk'):
            stub = source / fixture
            stub.parent.mkdir(parents=True, exist_ok=True)
            stub.write_text('fixture')
        targets = []
        for spec in sorted(RES.glob('rpm*.spec')):
            dest = self.root / spec.name
            install = re.search(r'^%install\n(.*?)(?=^%files)', spec.read_text(),
                                re.M | re.S).group(1)
            subprocess.run(['/bin/sh', '-ec', install.replace('%{buildroot}', str(dest))],
                           env=dict(self.env, HBB=str(source)), check=True)
            targets.append(dest)
        arch = self.root / 'arch'
        subprocess.run(['/bin/bash', '-ec', (RES / 'PKGBUILD').read_text() + '\npackage'],
                       env=dict(self.env, FLUTTER='1', HBB=str(source), pkgdir=str(arch)),
                       stdout=subprocess.DEVNULL, check=True)
        targets.append(arch)
        # Run the same Debian staging function used by Flutter, prebuilt and Sciter builds.
        build = (RES.parent / 'build.py').read_text()
        self.assertEqual(build.count('stage_deb_service('), 4)
        function = next(n for n in ast.parse(build).body if getattr(n, 'name', '') == 'stage_deb_service')
        namespace = {'system2': lambda command: subprocess.run(
            ['/bin/sh', '-ec', command], cwd=self.root, check=True)}
        exec(compile(ast.Module(body=[function], type_ignores=[]), 'build.py', 'exec'), namespace)
        namespace['stage_deb_service'](str(RES))
        targets.append(self.root / 'tmpdeb')
        for dest in targets:
            with self.subTest(target=dest.name):
                self.assertEqual((dest / ('usr/lib/systemd/system/' + UNIT)).read_bytes(),
                                 (RES / UNIT).read_bytes())
                helper = dest / HELPER[1:]
                self.assertEqual(helper.read_bytes(), (RES / 'linux-service-lifecycle').read_bytes())
                self.assertTrue(os.access(helper, os.X_OK))
                self.assertFalse((dest / 'etc/systemd/system').exists())

    def test_offline_image_enablement_and_foreign_debian_entrypoint(self):
        (self.root / 'run/systemd/system').rmdir()
        calls = self.hook('deb', 'postinst', 'configure')
        self.assertIn('deb-systemd-helper enable ' + UNIT, calls)
        self.assertFalse(any(' start ' in c for c in calls))
        cli = self.root / 'usr/bin/rustdesk'
        cli.unlink()
        cli.write_text('local admin binary')
        with self.assertRaises(subprocess.CalledProcessError):
            self.hook('deb', 'postinst', 'configure')
        self.assertEqual(cli.read_text(), 'local admin binary')
        self.assertEqual(self.log.read_text(), '')


if __name__ == '__main__':
    unittest.main()
