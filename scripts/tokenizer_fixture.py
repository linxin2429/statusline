# 用 tiktoken 0.12.0 生成 o200k_base 分词对照数据，供 src/tokenizer/tests.rs 读取。
#
#   .venv/bin/python scripts/tokenizer_fixture.py generate        生成 tests/tokenizer/ 下的用例
#   .venv/bin/python scripts/tokenizer_fixture.py show TEXT        打印 TEXT 的 token 与切分
#   .venv/bin/python scripts/tokenizer_fixture.py rollout OUT      从 ~/.codex/sessions 抽取助手消息，
#                                                                   写出本地对照文件（不得提交）
#
# 随机串与穷举串不存原文，Rust 测试用同样的 splitmix64 和字母表重新生成，只比较分组哈希：
# 每组对各用例的 token 依次做 FNV-1a（按 u32 字），用例之间混入 0xFFFFFFFF。

import argparse
import itertools
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
os.environ["TIKTOKEN_CACHE_DIR"] = str(ROOT / "encodings")

import tiktoken  # noqa: E402

if tiktoken.__version__ != "0.12.0":
    sys.exit(f"需要 tiktoken 0.12.0，当前为 {tiktoken.__version__}")

ENCODING = tiktoken.get_encoding("o200k_base")
OUT = ROOT / "tests" / "tokenizer"
MASK = (1 << 64) - 1
FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3
SEPARATOR = 0xFFFFFFFF
THREADS = os.cpu_count() or 1


class SplitMix64:
    def __init__(self, seed):
        self.state = seed

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        return z ^ (z >> 31)


def fnv(h, tokens):
    for t in tokens:
        h = ((h ^ t) * FNV_PRIME) & MASK
    return ((h ^ SEPARATOR) * FNV_PRIME) & MASK


def encode_all(texts):
    return ENCODING.encode_ordinary_batch(texts, num_threads=THREADS)


# 易错字符：各通用类别、全部空白、形似空白的格式字符、缩写与大小写折叠、组合标记、各类数字、emoji。
TRICKY = [
    *"aAbBzZeEsStTrRvVmMlLdDkKxX", "a", "e", "s", "t",
    *"0123456789", "1", "9",
    *"!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~", "'", "'", "/", ".",
    " ", " ", " ", " ", "  ", "\t", "\n", "\n", "\n\n", "\r", "\r\n", "\x0b", "\x0c", "\x85", "\xa0",
    "\u1680", "\u2000", "\u2003", "\u200a", "\u2028", "\u2029", "\u202f", "\u205f", "\u3000",
    "\x00", "\x1c", "\x1f", "\x7f", "\u180e", "\u200b", "\u200c", "\u200d", "\u2060", "\ufeff",
    "'s", "'S", "'ſ", "ſ", "'t", "'T", "'re", "'RE", "'rE", "'ve", "'Ve", "'m", "'M", "'ll", "'lL",
    "'LL", "'d", "'D", "'x", "\u2019", "\u2019s", "\u212a",
    "é", "É", "ß", "ẞ", "ø", "Ø", "ı", "İ", "ǅ", "ǆ", "Ǆ", "ᾈ", "ﬁ", "α", "Ω", "ж", "Ж",
    "ʰ", "ˇ", "ᵃ", "ー", "々", "中", "文", "字", "あ", "ア", "한", "א", "ب", "ก", "ༀ", "ꀀ", "𠀀",
    "\u0301", "\u0300", "\u20dd", "\u0903", "\u093f", "\u0e31", "\ufe0f", "\U000e0100", "e\u0301",
    "٣", "४", "１", "²", "½", "①", "Ⅻ", "〇", "𝟘", "𐄇",
    "€", "©", "→", "∑", "😀", "👍", "🏽", "👍🏽", "👨\u200d👩\u200d👧", "🇨🇳", "·", "—", "“", "”",
    "、", "。", "，", "\ue000", "\u0378", "\uffff", "\U0010ffff", "\U0001d400", "\U0001d41a",
]

# 常见词块，使随机串里出现较长的字母段，覆盖 BPE 合并。
WORDS = [
    "the", "ing", "tion", "er", "an", "re", "on", "Hello", "World", "token", "rate", "status",
    "line", "Codex", "Claude", "API", "JSON", "HTTP", "id", "fn", "let", "self", "return", "import",
    " ", " ", " ", "  ", "\n", "\n\n", "\t", ".", ",", "_", "-", "::", "()", "{}", "=>", "->", "\"",
    "'s", "'ll", "'t", "0", "12", "345", "2026", "中文", "分词", "状态栏", "，", "。", "😀", "é", "ß",
    "ſ", "İ", "ǅ", "\u0301", "ー", "한국어", "日本語", "Ж", "Ω",
]

# 穷举长度 1–4 的全部组合。
EXHAUSTIVE = [" ", "\n", "\r", "\t", "\u3000", "a", "A", "'", "s", "ſ", "1", "!", "/", "\u0301"]

# 每个码点放进的上下文，{} 处为该码点。
CONTEXTS = ["{}", "a{}", "A{}a", "A{}Aa", "{}a", "{}A", " {}", "!{}", "1{}", "x{} \ny", "{}\n", "{}'s", "'{}",
            "a'{}b", "{}{}{}{}"]


def random_texts(seed, count, max_len, alphabet):
    rng = SplitMix64(seed)
    for _ in range(count):
        length = 1 + rng.next() % max_len
        yield "".join(alphabet[rng.next() % len(alphabet)] for _ in range(length))


def exhaustive_texts(max_len, alphabet):
    for length in range(1, max_len + 1):
        for combo in itertools.product(alphabet, repeat=length):
            yield "".join(combo)


def write_groups(name, header, texts, group):
    texts = list(texts)
    encoded = encode_all(texts)
    lines = [json.dumps(header, ensure_ascii=False)]
    for start in range(0, len(texts), group):
        h, n = FNV_OFFSET, 0
        for tokens in encoded[start:start + group]:
            h = fnv(h, tokens)
            n += len(tokens)
        lines.append(f"{h:016x} {n}")
    (OUT / name).write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{name}: {len(texts)} 条")


def write_codepoints():
    lines = [json.dumps({"contexts": CONTEXTS, "chunk": 256}, ensure_ascii=False)]
    total = 0
    for start in range(0, 0x110000, 256):
        if 0xD800 <= start < 0xE000:
            continue
        chars = [chr(c) for c in range(start, start + 256)]
        texts = [context.replace("{}", c) for c in chars for context in CONTEXTS]
        h, n = FNV_OFFSET, 0
        for tokens in encode_all(texts):
            h = fnv(h, tokens)
            n += len(tokens)
        total += len(texts)
        lines.append(f"{start:x} {h:016x} {n}")
    (OUT / "codepoints.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"codepoints.txt: {total} 条")


def directed_texts():
    texts = [
        "", "a", " ", "\n", "hello world", "Hello World", "HELLO WORLD", "hello   world", "hello   ",
        "  hello", "\thello", "\n hello", "hello\n\nworld", "a \n b", "a  \n\n  b", "a\r\nb", "a\r\n\r\n b",
        " \r", "\r ", "\n\r", "   \n", "\n   ", "\n   x", "   ", "x   ", "\u3000\u3000x", "\xa0x", "\u2028x",
        "x\u2029\u2029y", "\x0bx", "\x0c\x0c", "\x85\n", "\x1c\x1dx", "\u200bx", "\ufeffhello", "x\u200b\u200by",
        "don't", "DON'T", "I'm", "I'M", "we're", "WE'RE", "they've", "THEY'VE", "you'll", "YOU'LL", "he'd",
        "HE'D", "it's", "IT'S", "It'S", "it'ſ", "IT'ſ", "itſ", "ſ", "'s", " 's", "''s", "'ss", "'sa", "'lla",
        "'l", "'r", "'ree", "x'Ll", "x'lL", "x'Re", "x'vE", "x'x", "x’s", "ǅ's", "ǅǅ'S", "AB'll", "aB'd",
        "Ǆungla", "ǅungla", "ǆungla", "ᾈᾈ", "İstanbul", "ıi", "Straße", "STRASSE", "ẞ", "K\u212a",
        "e\u0301", "E\u0301", "\u0301", "\u0301a", "\u0301\u0301", "a\u0301\u0301", " \u0301", "!\u0301x",
        "\u0301'S", "Ａ\u0301ｂ", "ʰa", "Aʰ", "AʰB", "ʰ", "ー", "カー", "々々", "ABCdef", "ABC", "ABCdEF",
        "aBC", "aBc", "Abc", "XMLHttpRequest", "getHTTPResponseCode", "snake_case_name", "kebab-case-name",
        "1", "12", "123", "1234", "12345678", "3.14159", "1,000,000", "-42", "+1e10", "0x1F", "v1.2.3",
        "abc123def", "١٢٣٤٥", "४२", "１２３４", "²³", "½¼", "①②③④", "ⅫⅫ", "〇〇〇〇", "𝟘𝟙𝟚𝟛", "1²3",
        "!", "!!", "!!!\n\n", "...\n/", "//\n//", " //", "/*\n*/", "a/b/c", "a//\nb", " (\n", "):\r\n",
        "#include <stdio.h>", "<|endoftext|>", "<|im_start|>", "😀", "😀😀", " 😀", "👍🏽", "👨\u200d👩\u200d👧",
        "🇨🇳🇺🇸", "\ufe0f", "a\ufe0f", "中文", "你好，世界！", "状态栏显示 token 速率。", "日本語のテキスト",
        "한국어 텍스트", "Привет, мир!", "Γειά σου Κόσμε", "مرحبا بالعالم", "שלום עולם", "สวัสดีครับ",
        "नमस्ते दुनिया", "ℌ𝔢𝔩𝔩𝔬", "\U0001d400\U0001d41a", "\ue000\ue001", "\u0378", "\uffff", "\U0010ffff",
        "\x00", "\x00\x00a", "\x7f", "\t\t\tx", "\t\n\t", "a\tb", "x\n\n\n\ny",
    ]
    texts += [
        "fn main() {\n    let x = vec![1, 2, 3];\n    println!(\"{:?}\", x);\n}\n",
        "def f(x):\n\treturn x ** 2  # 平方\n\n\nclass A:\n    pass\n",
        "SELECT id, name FROM users WHERE created_at >= '2026-01-01';\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"text\":\"~12.3 tok/s\"}}",
        "$ cargo build --release 2>&1 | tail -n 20\n",
        "https://example.com/path?query=1&b=2#frag",
        "    if (a && b) || !c {\r\n        return;\r\n    }\r\n",
        "| 列 | 值 |\n| --- | --- |\n| a | 1 |\n",
        "- [x] 完成\n- [ ] 未完成\n\n> 引用\n",
    ]
    texts += [
        "a" * 300, "A" * 300, "aA" * 150, "=" * 500, "-" * 257, " " * 300, " " * 300 + "x", "\n" * 100,
        "😀" * 64, "中文" * 100, "1" * 100, "!@#$%^&*()" * 30, "ab12" * 80,
        "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODk=" * 6,
    ]
    for name in ["integration_test.py", "src/codex/live.rs", "docs/codex/01-provider.md", "docs/ccstatusline/02-render-engine.md"]:
        content = (ROOT / name).read_text(encoding="utf-8")
        texts.append(content[:6000])
    return texts


def write_directed():
    texts = directed_texts()
    lines = [json.dumps({"text": text, "tokens": tokens}, ensure_ascii=False)
             for text, tokens in zip(texts, encode_all(texts))]
    (OUT / "directed.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"directed.jsonl: {len(texts)} 条")


def generate():
    OUT.mkdir(parents=True, exist_ok=True)
    write_directed()
    specs = [
        ("random_short.txt", {"seed": 1, "count": 32000, "max_len": 32, "alphabet": TRICKY}, 16),
        ("random_long.txt", {"seed": 2, "count": 1000, "max_len": 400, "alphabet": TRICKY}, 4),
        ("random_words.txt", {"seed": 3, "count": 8000, "max_len": 64, "alphabet": WORDS}, 16),
    ]
    for name, header, group in specs:
        header["group"] = group
        texts = random_texts(header["seed"], header["count"], header["max_len"], header["alphabet"])
        write_groups(name, header, texts, group)
    header = {"max_len": 4, "alphabet": EXHAUSTIVE, "group": 64}
    write_groups("exhaustive.txt", header, exhaustive_texts(4, EXHAUSTIVE), 64)
    write_codepoints()


def show(text):
    tokens = ENCODING.encode_ordinary(text)
    print(tokens)
    print([ENCODING.decode_single_token_bytes(t) for t in tokens])


def assistant_texts(path):
    with path.open(encoding="utf-8") as lines:
        for line in lines:
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                # 正在写入的会话文件末行可能不完整。
                continue
            payload = record.get("payload") or {}
            if record.get("type") == "response_item" and payload.get("type") == "message" \
                    and payload.get("role") == "assistant":
                for part in payload.get("content") or []:
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        yield part["text"]


# 输出每行 {"text", "count", "hash"}，hash 为该文本 token 的 FNV-1a。内容来自本机会话，只用于本地对照。
def rollout(out):
    sessions = Path.home() / ".codex" / "sessions"
    texts = []
    for path in sorted(sessions.rglob("*.jsonl")):
        texts.extend(t for t in assistant_texts(path) if t)
    # 恢复或派生的会话会复制历史消息，去重后再对照。
    texts = list(dict.fromkeys(texts))
    with open(out, "w", encoding="utf-8") as f:
        for text, tokens in zip(texts, encode_all(texts)):
            f.write(json.dumps({"text": text, "count": len(tokens), "hash": f"{fnv(FNV_OFFSET, tokens):016x}"},
                               ensure_ascii=False) + "\n")
    print(f"{out}: {len(texts)} 条")


def main():
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("generate")
    commands.add_parser("show").add_argument("text")
    commands.add_parser("rollout").add_argument("out")
    args = parser.parse_args()
    if args.command == "generate":
        generate()
    elif args.command == "show":
        show(args.text)
    else:
        rollout(args.out)


if __name__ == "__main__":
    main()
