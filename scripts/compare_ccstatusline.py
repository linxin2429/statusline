import argparse
import difflib
import fcntl
import json
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
TESTS_DIR = REPO_ROOT / 'tests' / 'ccstatusline'
DEFAULT_CASES = TESTS_DIR / 'cases'
DEFAULT_DEVIATIONS = TESTS_DIR / 'deviations.txt'
EXPECTED_DIR = TESTS_DIR / 'expected'
ACCEPTED_DIR = TESTS_DIR / 'accepted'
DEFAULT_ORIGINAL = Path.home() / '.bun/install/global/node_modules/ccstatusline-zh/dist/ccstatusline.js'
DEFAULT_CANDIDATE = REPO_ROOT / 'target' / 'x86_64-unknown-linux-gnu' / 'release' / 'statusline'
# 输出里会出现 $WORK、$HOME 展开后的路径，固定运行目录才能让 golden 文件可复现
RUN_ROOT = Path('/tmp/ccsl-compare')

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


# golden 文件：{"code": 退出码, "stdout": [按 \n 拆分的行]}，用 "\n" 连接还原原始字节
def load_golden(path, label):
    if not path.exists():
        raise CaseError(f'缺少 golden 文件 {path.relative_to(REPO_ROOT)}')
    try:
        data = json.loads(path.read_text(encoding='utf-8'))
    except (OSError, json.JSONDecodeError) as exc:
        raise CaseError(f'无法读取 {path.relative_to(REPO_ROOT)}: {exc}') from exc
    if (not isinstance(data, dict) or set(data) != {'code', 'stdout'}
            or not isinstance(data['code'], int)
            or not isinstance(data['stdout'], list)
            or not all(isinstance(line, str) for line in data['stdout'])):
        raise CaseError(f'{path.relative_to(REPO_ROOT)} 格式应为 {{"code": 整数, "stdout": [字符串行]}}')
    stdout = '\n'.join(data['stdout']).encode('utf-8')
    return {'label': label, 'code': data['code'], 'stdout': stdout, 'stderr': b''}


def write_golden(path, result):
    # 返回是否有变化，内容相同时不改写文件
    try:
        text = result['stdout'].decode('utf-8')
    except UnicodeDecodeError as exc:
        raise CaseError(f'{result["label"]} 的 stdout 不是合法 UTF-8，无法录制: {exc}') from exc
    content = json.dumps({'code': result['code'], 'stdout': text.split('\n')},
                         ensure_ascii=False, indent=2) + '\n'
    if path.exists() and path.read_text(encoding='utf-8') == content:
        return False
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding='utf-8')
    return True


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


# 监督进程仅在成功启动并等到被测程序退出后才报告退出码。自身和 systemd-run 都必须正常退出。
SUPERVISOR = r"""
import json, subprocess, sys
code = subprocess.call(sys.argv[2:], env=json.loads(sys.argv[1]))
print(f'\nstatusline-exit={code}', file=sys.stderr)
"""


def run_detached(argv, cwd, env, stdin_bytes, timeout):
    # 通过 systemd 用户实例启动，进程祖先链上没有 tty，原版的 ps/stty 宽度探测不会读到运行者的终端
    cmd = ['systemd-run', '--user', '--pipe', '--wait', '--quiet', '--collect',
           '--expand-environment=no', f'--working-directory={cwd}',
           '-p', f'RuntimeMaxSec={timeout}s',
           sys.executable, '-IS', '-c', SUPERVISOR, json.dumps(env), *argv]
    try:
        proc = subprocess.run(cmd, input=stdin_bytes, capture_output=True, timeout=timeout + 10)
    except subprocess.TimeoutExpired as exc:
        raise CaseError(f'运行超时（{timeout}s）: {shlex.join(argv)}') from exc
    except OSError as exc:
        raise CaseError(f'启动 systemd-run 失败: {exc}') from exc
    stderr, marker, code = proc.stderr.rpartition(b'\nstatusline-exit=')
    if proc.returncode or not marker or not code.strip().isdigit():
        reason = proc.stderr.decode('utf-8', 'backslashreplace').strip()
        raise CaseError(f'systemd-run 或被测程序异常终止（退出码 {proc.returncode}）: {reason}')
    return int(code), proc.stdout, stderr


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


def same_output(a, b):
    return a['stdout'] == b['stdout'] and a['code'] == b['code']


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


def prepare_root(parser):
    # 固定目录用锁防止两个对照同时运行而互相清空目录；锁随进程退出释放
    lock = open(f'{RUN_ROOT}.lock', 'w')
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        parser.error(f'{RUN_ROOT} 正被另一个对照脚本使用')
    RUN_ROOT.mkdir(mode=0o700, exist_ok=True)
    if RUN_ROOT.is_symlink() or RUN_ROOT.stat().st_uid != os.getuid():
        parser.error(f'{RUN_ROOT} 不是当前用户的目录')
    return lock


def classify(reference, actual, accepted):
    # 未登记的用例必须与参照一致；登记的用例必须等于认可输出，与参照一致说明登记已过期
    if accepted is None:
        return ('PASS', None) if same_output(reference, actual) else ('FAIL', reference)
    if same_output(reference, actual):
        return 'STALE', None
    if same_output(accepted, actual):
        return 'DEVIATION', None
    return 'FAIL', accepted


def check_orphans(cases, deviations):
    # 不随 --only 过滤调用：用例删除、改为 volatile 或撤销登记后，旧 golden 文件必须一并删除
    errors = []
    known = {path.stem: case for path, case in cases}
    for name in deviations:
        if not any(name == stem or name == case.get('name') for stem, case in known.items()):
            errors.append(f'已知差异清单登记的 {name} 没有对应用例')
    for directory, need_deviation in ((EXPECTED_DIR, False), (ACCEPTED_DIR, True)):
        for path in sorted(directory.glob('*.json')):
            case = known.get(path.stem)
            valid = case is not None and not case.get('volatile', False)
            if valid and need_deviation:
                valid = deviation_reason(deviations, path.stem, case) is not None
            if not valid:
                what = '非 volatile 的登记用例' if need_deviation else '非 volatile 用例'
                errors.append(f'{path.relative_to(REPO_ROOT)} 没有对应的{what}，应删除')
    return errors


def deviation_reason(deviations, stem, case):
    return deviations.get(stem) or deviations.get(case.get('name', ''))


def record_case(args, programs, path, case, reason, root, counts):
    stem = path.stem
    expected_path = EXPECTED_DIR / f'{stem}.json'
    if args.record:
        expected = run_program('expected', programs['original'], case, root, args.timeout)
        changed = write_golden(expected_path, expected)
        counts['WROTE' if changed else 'UNCHANGED'] += 1
        if changed:
            print(f'WROTE    {expected_path.relative_to(REPO_ROOT)}')
    if args.accept and reason:
        expected = load_golden(expected_path, 'expected')
        actual = run_program('accepted', programs['candidate'], case, root, args.timeout)
        if same_output(expected, actual):
            counts['STALE'] += 1
            print(f'STALE    {path.name}: 输出已与原版一致，应删除 deviations.txt 中的登记')
            return
        accepted_path = ACCEPTED_DIR / f'{stem}.json'
        changed = write_golden(accepted_path, actual)
        counts['WROTE' if changed else 'UNCHANGED'] += 1
        if changed:
            print(f'WROTE    {accepted_path.relative_to(REPO_ROOT)}')
            print_diff(expected, actual)


def compare_case(args, programs, path, case, reason, root, counts):
    stem = path.stem
    if case.get('volatile', False):
        counts['VOLATILE'] += 1
        print(f'VOLATILE {path.name}')
        if not args.offline:
            print_result(run_program('original', programs['original'], case, root, args.timeout))
        print_result(run_program('candidate', programs['candidate'], case, root, args.timeout))
        return
    expected = load_golden(EXPECTED_DIR / f'{stem}.json', 'expected')
    accepted = load_golden(ACCEPTED_DIR / f'{stem}.json', 'accepted') if reason else None
    if args.offline:
        reference = expected
    else:
        reference = run_program('original', programs['original'], case, root, args.timeout)
    actual = run_program('candidate', programs['candidate'], case, root, args.timeout)
    status, diff_base = classify(reference, actual, accepted)
    counts[status] += 1
    note = {'DEVIATION': f'  ({reason})', 'STALE': '  输出已与原版一致，应删除 deviations.txt 中的登记'}
    print(f'{status:8} {path.name}{note.get(status, "")}')
    if diff_base is not None:
        print_diff(diff_base, actual)
    elif status == 'DEVIATION' and args.show:
        print_diff(reference, actual)
    if not args.offline and not same_output(expected, reference):
        counts['GOLDEN'] += 1
        print(f'GOLDEN   {path.name}: 原版输出与录制的 expected 不同（原版环境变化或 golden 过期，用 --record 重新录制）')
        print_diff(expected, reference)


def main():
    parser = argparse.ArgumentParser(description='逐字节对比 ccstatusline 原版、录制的 golden 文件与候选实现的输出')
    parser.add_argument('candidate', nargs='?', default=str(DEFAULT_CANDIDATE),
                        help='候选程序命令（按 shell 规则拆分），会追加 --config <path>，默认为 release 产物')
    parser.add_argument('--original', default=f'node {shlex.quote(str(DEFAULT_ORIGINAL))}',
                        help='原版命令，默认用 node 运行全局安装的 ccstatusline-zh bundle')
    parser.add_argument('--cases', type=Path, default=DEFAULT_CASES, help='用例目录')
    parser.add_argument('--only', action='append', default=[],
                        help='只运行文件名或 name 包含该子串的用例，可重复')
    parser.add_argument('--show', action='store_true', help='同时打印 DEVIATION 用例与参照的差异')
    parser.add_argument('--timeout', type=int, default=30, help='单次运行超时秒数')
    parser.add_argument('--deviations', type=Path, default=DEFAULT_DEVIATIONS,
                        help='已知差异清单，其中的用例须等于 accepted/ 下的认可输出')
    parser.add_argument('--offline', action='store_true',
                        help='不运行原版，与 expected/（登记用例为 accepted/）逐字节比较')
    parser.add_argument('--record', action='store_true', help='运行原版，重新生成 expected/')
    parser.add_argument('--accept', action='store_true', help='运行候选程序，重新生成登记用例的 accepted/')
    args = parser.parse_args()
    if args.offline and (args.record or args.accept):
        parser.error('--offline 不能与 --record、--accept 同时使用')
    deviations = load_deviations(args.deviations)

    programs = {}
    if not args.offline and (args.record or not args.accept):
        programs['original'] = resolve_command(parser, shlex.split(args.original))
    if args.accept or not args.record:
        programs['candidate'] = resolve_command(parser, shlex.split(args.candidate))
    case_files = sorted(args.cases.glob('*.json'))
    if not case_files:
        parser.error(f'{args.cases} 下没有用例')

    counts = dict.fromkeys(('PASS', 'DEVIATION', 'STALE', 'FAIL', 'VOLATILE', 'GOLDEN', 'ERROR', 'WROTE', 'UNCHANGED'), 0)
    cases = []
    for path in case_files:
        try:
            cases.append((path, load_case(path)))
        except CaseError as exc:
            counts['ERROR'] += 1
            print(f'ERROR    {path.name}: {exc}')
    if not args.only:
        for message in check_orphans(cases, deviations):
            counts['ERROR'] += 1
            print(f'ERROR    {message}')

    selected = [(path, case) for path, case in cases if matches(path, case, args.only)]
    if not selected:
        parser.error('没有匹配 --only 的用例')
    run_case = record_case if args.record or args.accept else compare_case
    lock = prepare_root(parser)
    with lock:
        try:
            if run_detached(['/usr/bin/true'], RUN_ROOT, {}, b'', args.timeout)[0] != 0:
                raise CaseError('执行环境自检失败')
        except CaseError as exc:
            print(f'ERROR    执行环境不可用: {exc}')
            return 1
        for path, case in selected:
            if (args.record or args.accept) and case.get('volatile', False):
                continue
            reason = deviation_reason(deviations, path.stem, case)
            try:
                run_case(args, programs, path, case, reason, RUN_ROOT, counts)
            except CaseError as exc:
                counts['ERROR'] += 1
                print(f'ERROR    {path.name}: {exc}')

    print(' '.join(f'{k}={v}' for k, v in counts.items() if v))
    return 1 if any(counts[k] for k in ('FAIL', 'STALE', 'GOLDEN', 'ERROR')) else 0


if __name__ == '__main__':
    sys.exit(main())
