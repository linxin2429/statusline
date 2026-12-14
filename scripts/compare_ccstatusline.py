import argparse
import difflib
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CASES = REPO_ROOT / 'tests' / 'ccstatusline' / 'cases'
DEFAULT_ORIGINAL = Path.home() / '.bun/install/global/node_modules/ccstatusline-zh/dist/ccstatusline.js'
DEFAULT_DEVIATIONS = REPO_ROOT / 'tests' / 'ccstatusline' / 'deviations.txt'

# setup 脚本使用固定的 git 身份和时间，两次运行生成相同的提交哈希
SETUP_GIT_ENV = {
    'GIT_AUTHOR_NAME': 'ccsl-test',
    'GIT_AUTHOR_EMAIL': 'ccsl-test@example.invalid',
    'GIT_COMMITTER_NAME': 'ccsl-test',
    'GIT_COMMITTER_EMAIL': 'ccsl-test@example.invalid',
    'GIT_AUTHOR_DATE': '2026-01-01T00:00:00+00:00',
    'GIT_COMMITTER_DATE': '2026-01-01T00:00:00+00:00',
    'GIT_CONFIG_NOSYSTEM': '1',
}


class CaseError(Exception):
    pass


def substitute(value, mapping):
    if isinstance(value, str):
        for key, real in mapping.items():
            value = value.replace(key, real)
        return value
    if isinstance(value, list):
        return [substitute(v, mapping) for v in value]
    if isinstance(value, dict):
        return {k: substitute(v, mapping) for k, v in value.items()}
    return value


def load_case(path):
    try:
        case = json.loads(path.read_text(encoding='utf-8'))
    except (OSError, json.JSONDecodeError) as exc:
        raise CaseError(f'无法读取用例: {exc}') from exc
    if not isinstance(case, dict):
        raise CaseError('用例必须是 JSON 对象')
    for key in ('name', 'settings', 'stdin'):
        if key not in case:
            raise CaseError(f'缺少字段 {key}')
    env = case.get('env', {})
    if not isinstance(env, dict) or not all(isinstance(v, str) for v in env.values()):
        raise CaseError('env 必须是字符串到字符串的对象')
    setup = case.get('setup')
    if setup is not None and not isinstance(setup, str):
        raise CaseError('setup 必须是字符串')
    args = case.get('args', [])
    if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
        raise CaseError('args 必须是字符串数组')
    return case


def load_deviations(path):
    # 每行“用例名<TAB>原因”，# 开头和空行忽略
    deviations = {}
    if not path.exists():
        return deviations
    for lineno, line in enumerate(path.read_text(encoding='utf-8').splitlines(), 1):
        if not line.strip() or line.startswith('#'):
            continue
        name, sep, reason = line.partition('\t')
        if not sep or not name or not reason.strip():
            raise SystemExit(f'{path}:{lineno}: 格式应为“用例名<TAB>原因”')
        deviations[name] = reason.strip()
    return deviations


def encode_stdin(stdin):
    # 对象按 Claude Code 的方式发送：紧凑 JSON 加换行；字符串原样发送，用于测试非法输入
    if isinstance(stdin, str):
        return stdin.encode('utf-8')
    return (json.dumps(stdin, ensure_ascii=False, separators=(',', ':')) + '\n').encode('utf-8')


def write_settings(path, settings):
    # 对象写成 JSON；字符串原样写入，用于测试损坏的配置；null 表示不创建配置文件
    if settings is None:
        return
    if isinstance(settings, str):
        path.write_text(settings, encoding='utf-8')
    else:
        path.write_text(json.dumps(settings, ensure_ascii=False, indent=2), encoding='utf-8')


def build_env(case_env, home):
    env = {'PATH': os.environ['PATH'], 'HOME': str(home)}
    env.update(case_env)
    # 模拟 Claude Code：它把自身终端宽度写入 COLUMNS，原版从同一个 tty 探测到相同宽度
    if 'COLUMNS' in env and 'CCSTATUSLINE_WIDTH' not in env:
        env['CCSTATUSLINE_WIDTH'] = env['COLUMNS']
    return env


def reset_dirs(root):
    for name in ('home', 'work', 'settings.json'):
        target = root / name
        # setup 可能把 settings.json 换成符号链接，链接悬空时 exists() 为假，须按链接本身删除
        if target.is_symlink():
            target.unlink()
        elif target.is_dir():
            shutil.rmtree(target)
        elif target.exists():
            target.unlink()
    (root / 'home').mkdir()
    (root / 'work').mkdir()


def run_setup(script, root, env):
    setup_env = dict(env)
    setup_env.update(SETUP_GIT_ENV)
    proc = subprocess.run(['bash', '-c', script], cwd=root / 'work', env=setup_env,
                          stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    if proc.returncode != 0:
        raise CaseError(f'setup 退出码 {proc.returncode}: {proc.stderr.decode("utf-8", "backslashreplace").strip()}')


def run_detached(argv, cwd, env, stdin_bytes, timeout):
    # 通过 systemd 用户实例启动，进程祖先链上没有 tty，原版的 ps/stty 宽度探测不会读到运行者的终端
    env_args = [f'{k}={v}' for k, v in env.items()]
    cmd = ['systemd-run', '--user', '--pipe', '--wait', '--quiet', '--collect',
           '--expand-environment=no', f'--working-directory={cwd}',
           '-p', f'RuntimeMaxSec={timeout}s',
           '/usr/bin/env', '-i', *env_args, *argv]
    try:
        proc = subprocess.run(cmd, input=stdin_bytes, capture_output=True, timeout=timeout + 10)
    except subprocess.TimeoutExpired as exc:
        raise CaseError(f'运行超时（{timeout}s）: {shlex.join(argv)}') from exc
    return proc.returncode, proc.stdout, proc.stderr


def run_program(label, command, case, root, timeout):
    reset_dirs(root)
    mapping = {'$WORK': str(root / 'work'), '$HOME': str(root / 'home')}
    settings = substitute(case['settings'], mapping)
    stdin = substitute(case['stdin'], mapping)
    env = build_env(substitute(case.get('env', {}), mapping), root / 'home')
    settings_path = root / 'settings.json'
    write_settings(settings_path, settings)
    if case.get('setup'):
        run_setup(substitute(case['setup'], mapping), root, env)
    # args 追加在程序之后；其中没有 --config 时再追加 --config <settings.json>
    extra = substitute(case.get('args', []), {**mapping, '$SETTINGS': str(settings_path)})
    argv = [*command, *extra]
    if '--config' not in extra:
        argv += ['--config', str(settings_path)]
    code, out, err = run_detached(argv, root / 'work', env, encode_stdin(stdin), timeout)
    return {'label': label, 'code': code, 'stdout': out, 'stderr': err}


def visible(data):
    text = data.decode('utf-8', 'backslashreplace')
    parts = []
    for ch in text:
        if ch == '\x1b':
            parts.append('\\e')
        elif ch == '\xa0':
            parts.append('\\u00a0')
        elif ch == '\\':
            parts.append('\\\\')
        elif ch != '\n' and (ord(ch) < 0x20 or ord(ch) == 0x7f):
            parts.append(f'\\x{ord(ch):02x}')
        else:
            parts.append(ch)
    return ''.join(parts).split('\n')


def print_result(result):
    print(f'  [{result["label"]}] exit={result["code"]}')
    for line in visible(result['stdout']):
        print(f'    | {line}')


def print_diff(a, b):
    diff = difflib.unified_diff(visible(a['stdout']), visible(b['stdout']),
                                fromfile=a['label'], tofile=b['label'], lineterm='')
    for line in diff:
        print(f'    {line}')
    if a['code'] != b['code']:
        print(f'    exit: {a["label"]}={a["code"]} {b["label"]}={b["code"]}')
    for r in (a, b):
        if r['stderr']:
            print(f'  [{r["label"]} stderr]')
            for line in r['stderr'].decode('utf-8', 'backslashreplace').rstrip('\n').split('\n'):
                print(f'    ! {line}')


def resolve_command(parser, argv):
    # 用例可以覆盖 PATH（如 jj 假脚本），程序本身必须按外层 PATH 解析，否则会换成另一个 node 版本
    exe = shutil.which(argv[0])
    if exe is None:
        parser.error(f'找不到可执行文件: {argv[0]}')
    return [os.path.abspath(exe), *argv[1:]]


def matches(path, case, filters):
    if not filters:
        return True
    return any(f in path.stem or f in case.get('name', '') for f in filters)


def main():
    parser = argparse.ArgumentParser(description='逐字节对比 ccstatusline 原版与候选实现的输出')
    parser.add_argument('candidate', help='候选程序命令（按 shell 规则拆分），会追加 --config <path>')
    parser.add_argument('--original', default=f'node {shlex.quote(str(DEFAULT_ORIGINAL))}',
                        help='原版命令，默认用 node 运行全局安装的 ccstatusline-zh bundle')
    parser.add_argument('--cases', type=Path, default=DEFAULT_CASES, help='用例目录')
    parser.add_argument('--only', action='append', default=[],
                        help='只运行文件名或 name 包含该子串的用例，可重复')
    parser.add_argument('--show', action='store_true', help='打印失败用例的差异和 stderr')
    parser.add_argument('--timeout', type=int, default=30, help='单次运行超时秒数')
    parser.add_argument('--deviations', type=Path, default=DEFAULT_DEVIATIONS,
                        help='已知偏差清单，其中的用例输出不同时记为 DEVIATION')
    args = parser.parse_args()
    deviations = load_deviations(args.deviations)

    if shutil.which('systemd-run') is None:
        parser.error('需要 systemd-run（systemd 用户实例）来隔离 tty')
    original = resolve_command(parser, shlex.split(args.original))
    candidate = resolve_command(parser, shlex.split(args.candidate))
    case_files = sorted(args.cases.glob('*.json'))
    if not case_files:
        parser.error(f'{args.cases} 下没有用例')

    counts = {'PASS': 0, 'FAIL': 0, 'DEVIATION': 0, 'VOLATILE': 0, 'ERROR': 0}
    with tempfile.TemporaryDirectory(prefix='ccsl-compare-') as tmp:
        root = Path(tmp)
        for path in case_files:
            try:
                case = load_case(path)
            except CaseError as exc:
                counts['ERROR'] += 1
                print(f'ERROR    {path.name}: {exc}')
                continue
            if not matches(path, case, args.only):
                continue
            try:
                expected = run_program('original', original, case, root, args.timeout)
                actual = run_program('candidate', candidate, case, root, args.timeout)
            except CaseError as exc:
                counts['ERROR'] += 1
                print(f'ERROR    {path.name}: {exc}')
                continue
            if case.get('volatile', False):
                counts['VOLATILE'] += 1
                print(f'VOLATILE {path.name}')
                print_result(expected)
                print_result(actual)
                continue
            same = expected['stdout'] == actual['stdout'] and expected['code'] == actual['code']
            reason = deviations.get(path.stem) or deviations.get(case.get('name', ''))
            status = 'PASS' if same else ('DEVIATION' if reason else 'FAIL')
            counts[status] += 1
            print(f'{status:8} {path.name}' + (f'  ({reason})' if status == 'DEVIATION' else ''))
            if not same and args.show:
                print_diff(expected, actual)

    print(' '.join(f'{k}={v}' for k, v in counts.items()))
    return 1 if counts['FAIL'] or counts['ERROR'] else 0


if __name__ == '__main__':
    sys.exit(main())
