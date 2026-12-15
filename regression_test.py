import hashlib
import json
import os
import stat
import subprocess
import tempfile
import time
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

RELEASE = Path(__file__).parent / 'target/x86_64-unknown-linux-gnu/release/statusline'
BINARY = Path(os.environ.get('STATUSLINE', RELEASE)).resolve()


class ClaudeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.work = self.home / 'work'
        self.work.mkdir()
        self.env = {'HOME': temp.name, 'PATH': f'{temp.name}:/usr/bin:/bin', 'GIT_CONFIG_NOSYSTEM': '1',
                    'CCSTATUSLINE_WIDTH': '200'}
        self.config = self.home / 'settings.json'

    def git(self, *args):
        subprocess.run(['/usr/bin/git', *args], cwd=self.work, env=self.env, check=True, capture_output=True)

    def script(self, name, body):
        path = self.home / name
        path.write_text('#!/bin/sh\n' + body)
        path.chmod(0o700)
        return path

    def render(self, *widgets, stdout=subprocess.PIPE):
        items = [{'type': name, 'id': str(i)} for i, name in enumerate(widgets)]
        self.config.write_text(json.dumps({'version': 3, 'lines': [items], 'colorLevel': 0, 'gitCacheTtlSeconds': 60}))
        return subprocess.run([BINARY, '--config', self.config], cwd=self.work, env=self.env,
                              input=json.dumps({'cwd': str(self.work)}), text=True, timeout=8,
                              stdout=stdout, stderr=subprocess.PIPE)

    def test_private_hook_and_stdout_errors(self):
        data = {'session_id': 'demo', 'hook_event_name': 'UserPromptSubmit', 'prompt': '/review'}
        path = self.home / '.cache/ccstatusline/skills/skills-demo.jsonl'
        for existing in (False, True):
            if existing:
                path.chmod(0o644)
                path.parent.chmod(0o755)
            subprocess.run([BINARY, '--hook'], env=self.env, input=json.dumps(data), text=True, umask=0o022, check=True)
            self.assertEqual(stat.S_IMODE(path.parent.stat().st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        with open('/dev/full', 'wb') as full:
            result = self.render('git-branch', stdout=full)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('stdout', result.stderr)
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, 'wb') as pipe:
            result = self.render('git-branch', stdout=pipe)
        self.assertEqual((result.returncode, result.stderr), (0, ''))

    def test_diff_failure_and_recovery(self):
        self.git('init', '-b', 'main')
        (self.work / 'a').write_text('line\n')
        self.git('add', 'a')
        for condition in ['[ "$1" = diff ]', '[ "$2" = --cached ]']:
            fake = self.script('git', f'if {condition}; then exit 77; fi\nexec /usr/bin/git "$@"')
            result = self.render('git-changes')
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('git diff', result.stderr)
            self.assertEqual(result.stdout, '')
            fake.unlink()
        self.assertIn('(+1,-0)', self.render('git-changes').stdout)

    def test_git_cache_contains_no_remote_credentials(self):
        self.git('init', '-b', 'main')
        self.git('remote', 'add', 'origin', 'https://user:secret1@github.com/org/repo.git?token=secret2')
        self.git('remote', 'add', 'other', 'https://secret3@github.com/foo/bar')
        self.git('config', 'remote.origin.partialclonefilter', 'blob:none')
        self.git('config', 'remote.origin.promisor', 'true')
        result = self.render('git-origin-repo', 'git-branch')
        self.assertIn('repo', result.stdout)
        path, = (self.home / '.cache/statusline/git').glob('*.json')
        self.assertNotIn('secret', path.read_text() + result.stdout + result.stderr)
        old = json.loads(path.read_text())
        del old['version']
        old['entries']['remotes'] = {'at': 0, 'v': [{'name': 'origin', 'url': 'secret4'}]}
        path.write_text(json.dumps(old))
        self.assertIn('repo', self.render('git-origin-repo').stdout)
        self.assertNotIn('secret', path.read_text())

    def test_review_refresh_and_backoff(self):
        self.git('init', '-b', 'main')
        self.git('-c', 'user.name=t', '-c', 'user.email=t@e', 'commit', '--allow-empty', '-m', 'init')
        self.git('tag', 'main')
        self.git('remote', 'add', 'origin', 'https://github.com/org/repo.git')
        key = hashlib.sha256(os.fsencode(self.work) + b'\0branch:main').hexdigest()[:16]
        path = self.home / f'.cache/ccstatusline/git-review/git-review-{key}.json'
        path.parent.mkdir(parents=True)
        path.write_text('{"number":7,"url":"u","state":"OPEN"}')
        calls = self.home / 'calls'
        for count, response in enumerate(["echo 'no pull requests found for branch main' >&2; exit 1",
                                          "echo 'HTTP 502' >&2; exit 1",
                                          """echo '{"number":8,"url":"v","state":"OPEN"}'"""], 1):
            self.script('gh', '[ "$1" = --version ] && exit 0\necho "$@" >> "$HOME/calls"\n' + response)
            os.utime(path, (1, 1))
            result = self.render('git-status', 'git-review', 'git-ci-status')
            self.assertNotIn('#7', result.stdout)
            self.assertIn('查询中', result.stdout)
            deadline = time.monotonic() + 4
            while path.stat().st_mtime == 1 or Path(f'{path}.lock').exists():
                self.assertLess(time.monotonic(), deadline, result.stderr)
                time.sleep(0.01)
            for _ in range(3):
                result = self.render('git-review')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(['无', '不可用', '#8'][count - 1], result.stdout)
            self.assertEqual(len(calls.read_text().splitlines()), count)
            self.assertTrue(calls.read_text().strip().endswith('-- main'))
        # 刷新子进程的 stderr 是日志文件：只有 502 那次失败，“没有 PR”不算失败
        log = self.home / '.cache/statusline/git-review.log'
        self.assertEqual(stat.S_IMODE(log.stat().st_mode), 0o600)
        self.assertEqual(log.read_text().count('刷新 PR 失败'), 1, log.read_text())
        self.assertIn('gh: exit status: 1', log.read_text())

    def test_review_refresh_logs_malformed_args(self):
        # 退出码与原版一样为 0，原因写到 stderr（后台运行时即刷新日志）
        result = subprocess.run([BINARY, '--internal-refresh-git-review-cache', self.work, 'bogus', 'branch:main'],
                                env=self.env, capture_output=True, text=True, timeout=8)
        self.assertEqual(result.returncode, 0)
        self.assertIn('PR 刷新参数无效', result.stderr)
        self.assertFalse((self.home / '.cache/ccstatusline').exists())

    def test_entry_arguments(self):
        def run(*args, home=self.env['HOME']):
            return subprocess.run([BINARY, *args], env={**self.env, 'HOME': home}, input='', capture_output=True,
                                  text=True, timeout=8)
        # --version 不需要主目录；其他模式在主目录无效时报错
        version = run('--config', '--version', home='relative')
        self.assertEqual(version.returncode, 0)
        self.assertRegex(version.stdout, r'^\d+\.\d+\.\d+\n$')
        hook = run('--hook', home='relative')
        self.assertEqual(hook.returncode, 1)
        self.assertIn('主目录', hook.stderr)
        # --config 缺少路径时，hook 模式同样报错，且不触碰主目录
        for args in [('--config',), ('--hook', '--config')]:
            result = run(*args)
            self.assertEqual((result.returncode, result.stdout), (1, ''))
            self.assertIn('--config', result.stderr)
        self.assertFalse((self.home / '.cache').exists())
        invalid = run('--config', self.config)
        self.assertEqual((invalid.returncode, invalid.stderr), (1, 'statusline: stdin 没有输入\n'))

    def test_review_metadata_survives_denied_checks(self):
        self.git('init', '-b', 'main')
        self.git('remote', 'add', 'origin', 'https://github.com/org/repo.git')
        self.script('gh', """case "$4" in
            *statusCheckRollup*) echo 'statusCheckRollup permission denied' >&2; exit 1;;
            *) echo '{"number":12,"url":"u","state":"OPEN"}';;
        esac""")
        subprocess.run([BINARY, '--internal-refresh-git-review-cache', self.work, 'checks', 'branch:main'],
                       env=self.env, check=True, timeout=8)
        result = self.render('git-review', 'git-ci-status')
        self.assertIn('#12', result.stdout)

    @unittest.skipIf(os.getuid() == 0, 'root 可读取 000 文件')
    def test_failed_scan_recovers_without_mtime_change(self):
        path = self.home / '.claude/projects/demo/a.jsonl'
        path.parent.mkdir(parents=True)
        ts = datetime.now(timezone.utc) - timedelta(hours=1)
        path.write_text(json.dumps({'timestamp': ts.isoformat(), 'message': {'usage': {'input_tokens': 1, 'output_tokens': 1}}}))
        path.chmod(0)
        failed = self.render('block-timer')
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn('a.jsonl', failed.stderr)
        self.assertFalse(list((self.home / '.cache/statusline/block').glob('*.json')))
        path.chmod(0o600)
        self.assertIn('1时', self.render('block-timer').stdout)
