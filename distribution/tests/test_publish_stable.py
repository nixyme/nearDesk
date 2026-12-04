import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location('publish_stable', Path(__file__).parents[1] / 'publish_stable.py')
publish = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publish)


class StablePublicationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.workspace = Path(self.temp.name)
        self.release = self.workspace / 'dist/release-1.5.154'
        self.release.mkdir(parents=True)
        self.manifest = {'version': '1.5.154', 'sequence': 161, 'platform': 'windows-x86_64',
                         'components': [{'kind': 'host', 'files': [{'path': 'NearDesk.exe'},
                                                                  {'path': 'neardesk.dll'}]}]}
        self.write_manifest()
        self.key = self.workspace / 'existing-key'
        self.key.touch()
        self.addCleanup(patch.stopall)
        patch.object(publish, 'WORKSPACE', self.workspace).start()
        patch.dict(os.environ, {}, clear=True).start()

    def write_manifest(self):
        (self.release / 'manifest.json').write_text(json.dumps({'payload': json.dumps(self.manifest)}))

    def test_version_lookup_is_independent_of_current_directory(self):
        root, info = publish.release_input('1.5.154')
        self.assertEqual(root, self.release)
        self.assertEqual(info['sequence'], 161)
        self.manifest['version'] = '1.5.153'
        self.write_manifest()
        with self.assertRaisesRegex(ValueError, 'not requested version'):
            publish.release_input('1.5.154')

    def test_wrong_application_identity_cannot_reach_stable(self):
        self.manifest['components'][0]['files'][0]['path'] = 'NearDeskTest.exe'
        self.write_manifest()
        with self.assertRaisesRegex(ValueError, 'application identity'):
            publish.release_input('1.5.154')

    def test_identity_precedence_and_no_fallback_after_missing_override(self):
        default = self.workspace / publish.WEBOTA_IDENTITY
        default.parent.mkdir(parents=True)
        default.touch()
        with patch.object(Path, 'home', return_value=self.workspace):
            self.assertEqual(publish.identity_path(), default)
            os.environ['WEBOTA_CLOUD_SSH_KEY'] = str(self.key)
            self.assertEqual(publish.identity_path(), self.key)
            os.environ['NEARDESK_PUBLISH_IDENTITY'] = str(self.workspace / 'missing')
            with self.assertRaisesRegex(ValueError, 'SSH identity unavailable'):
                publish.identity_path()
            self.assertEqual(publish.identity_path(str(self.key)), self.key)

    def invoke(self, check=False, remote_sequence=159, verified=True):
        deploy = Mock()
        deploy.deploy.return_value = {'committed': True, 'http_verified': verified}
        output = io.StringIO()
        with patch.object(publish, 'publisher', return_value=deploy), \
                patch.object(publish, 'preflight', return_value={'version': '1.5.153', 'sequence': remote_sequence}), \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(io.StringIO()):
            argv = ['1.5.154', '--identity', str(self.key)] + (['--check'] if check else [])
            code = publish.main(argv)
        return code, output.getvalue(), deploy

    def test_check_never_publishes(self):
        code, output, deploy = self.invoke(check=True)
        self.assertEqual(code, 0)
        self.assertFalse(json.loads(output)['published'])
        deploy.deploy.assert_not_called()

    def test_newer_remote_sequence_is_not_overwritten(self):
        code, _, deploy = self.invoke(remote_sequence=162)
        self.assertNotEqual(code, 0)
        deploy.deploy.assert_not_called()

    def test_existing_publisher_receives_exact_stable_destination(self):
        code, output, deploy = self.invoke(remote_sequence=161)
        self.assertEqual(code, 0)
        self.assertTrue(json.loads(output)['http_verified'])
        deploy.deploy.assert_called_once_with(self.release, publish.SSH_HOST,
                                             '/srv/neardesk/updates/stable', publish.PUBLIC_URL, self.key)

    def test_http_failure_keeps_committed_receipt_and_fails(self):
        code, output, _ = self.invoke(verified=False)
        self.assertNotEqual(code, 0)
        receipt = json.loads(output)
        self.assertTrue(receipt['committed'])
        self.assertFalse(receipt['http_verified'])


if __name__ == '__main__':
    unittest.main()
