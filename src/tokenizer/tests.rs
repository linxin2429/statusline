// 与 tiktoken 0.12.0 的对照测试，数据由 scripts/tokenizer_fixture.py 生成。
// 随机、穷举和码点用例只存分组哈希，这里按同样规则重新生成文本并计算哈希。

use super::{count, encode, pretokenize};
use serde_json::Value;
use std::thread;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x100_0000_01b3;

fn fnv(mut h: u64, tokens: &[u32]) -> u64 {
    for &t in tokens.iter().chain(&[u32::MAX]) {
        h = (h ^ u64::from(t)).wrapping_mul(FNV_PRIME);
    }
    h
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

fn header(fixture: &str) -> (Value, impl Iterator<Item = &str>) {
    let mut lines = fixture.lines();
    let header = serde_json::from_str(lines.next().expect("缺少文件头")).expect("文件头不是 JSON");
    (header, lines)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("应为数组")
        .iter()
        .map(|s| s.as_str().expect("应为字符串").to_owned())
        .collect()
}

fn number(value: &Value) -> usize {
    value.as_u64().expect("应为整数") as usize
}

fn parse_group(line: &str) -> (u64, usize) {
    let (hash, n) = line.split_once(' ').expect("分组行格式错误");
    (
        u64::from_str_radix(hash, 16).expect("哈希无效"),
        n.parse().expect("计数无效"),
    )
}

// 按组比较哈希和 token 数，不一致时列出该组文本和本实现的结果，便于用 show 子命令核对。
fn check_groups(name: &str, texts: &[String], group: usize, expected: Vec<(u64, usize)>) {
    assert_eq!(
        texts.len().div_ceil(group),
        expected.len(),
        "{name} 的分组数不符"
    );
    let failures: Vec<String> = texts
        .chunks(group)
        .zip(expected)
        .enumerate()
        .filter_map(|(index, (texts, (hash, n)))| {
            let encoded: Vec<Vec<u32>> = texts.iter().map(|t| encode(t)).collect();
            let actual = encoded.iter().fold(FNV_OFFSET, |h, tokens| fnv(h, tokens));
            let total: usize = encoded.iter().map(Vec::len).sum();
            (actual != hash || total != n).then(|| {
                let detail: Vec<String> = texts
                    .iter()
                    .zip(&encoded)
                    .map(|(t, e)| format!("  {t:?} => {e:?}"))
                    .collect();
                format!(
                    "{name} 第 {index} 组（预期 {n} 个 token，实际 {total}）:\n{}",
                    detail.join("\n")
                )
            })
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} 组不一致\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn check_random(fixture: &str, name: &str) {
    let (header, lines) = header(fixture);
    let alphabet = strings(&header["alphabet"]);
    let max_len = header["max_len"].as_u64().unwrap();
    let mut rng = SplitMix64(header["seed"].as_u64().unwrap());
    let texts: Vec<String> = (0..number(&header["count"]))
        .map(|_| {
            let len = 1 + rng.next() % max_len;
            (0..len)
                .map(|_| alphabet[(rng.next() % alphabet.len() as u64) as usize].as_str())
                .collect()
        })
        .collect();
    check_groups(
        name,
        &texts,
        number(&header["group"]),
        lines.map(parse_group).collect(),
    );
}

#[test]
fn directed() {
    let mut cases = 0;
    for line in include_str!("../../tests/tokenizer/directed.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let text = case["text"].as_str().unwrap();
        let expected: Vec<u32> = case["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(encode(text), expected, "{text:?}");
        assert_eq!(count(text), expected.len(), "{text:?}");
        cases += 1;
    }
    assert!(cases > 200);
}

#[test]
fn random_short() {
    check_random(
        include_str!("../../tests/tokenizer/random_short.txt"),
        "random_short",
    );
}

#[test]
fn random_long() {
    check_random(
        include_str!("../../tests/tokenizer/random_long.txt"),
        "random_long",
    );
}

#[test]
fn random_words() {
    check_random(
        include_str!("../../tests/tokenizer/random_words.txt"),
        "random_words",
    );
}

#[test]
fn exhaustive() {
    let (header, lines) = header(include_str!("../../tests/tokenizer/exhaustive.txt"));
    let alphabet = strings(&header["alphabet"]);
    let mut texts = Vec::new();
    // 与 itertools.product 相同的顺序：最右位变化最快。
    for len in 1..=number(&header["max_len"]) as u32 {
        for mut index in 0..alphabet.len().pow(len) {
            let mut parts = Vec::with_capacity(len as usize);
            for _ in 0..len {
                parts.push(alphabet[index % alphabet.len()].as_str());
                index /= alphabet.len();
            }
            parts.reverse();
            texts.push(parts.concat());
        }
    }
    check_groups(
        "exhaustive",
        &texts,
        number(&header["group"]),
        lines.map(parse_group).collect(),
    );
}

// 全部码点（不含代理项），每 256 个码点乘以全部上下文为一组。
#[test]
fn codepoints() {
    let (header, lines) = header(include_str!("../../tests/tokenizer/codepoints.txt"));
    let contexts = strings(&header["contexts"]);
    let chunk = number(&header["chunk"]) as u32;
    let rows: Vec<(u32, u64, usize)> = lines
        .map(|line| {
            let (start, rest) = line.split_once(' ').unwrap();
            let (hash, n) = parse_group(rest);
            (u32::from_str_radix(start, 16).unwrap(), hash, n)
        })
        .collect();
    assert_eq!(rows.len(), (0x110000 - 0x800) / chunk as usize);
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    let failures: Vec<String> = thread::scope(|scope| {
        let handles: Vec<_> = rows
            .chunks(rows.len().div_ceil(workers))
            .map(|rows| {
                let contexts = &contexts;
                scope.spawn(move || {
                    let mut failures = Vec::new();
                    for &(start, hash, n) in rows {
                        let (mut actual, mut total) = (FNV_OFFSET, 0);
                        for c in (start..start + chunk).map(|c| char::from_u32(c).unwrap()) {
                            for context in contexts {
                                let tokens =
                                    encode(&context.replace("{}", c.encode_utf8(&mut [0; 4])));
                                actual = fnv(actual, &tokens);
                                total += tokens.len();
                            }
                        }
                        if actual != hash || total != n {
                            failures.push(format!(
                                "U+{start:04X} 起的一组（预期 {n} 个 token，实际 {total}）"
                            ));
                        }
                    }
                    failures
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    assert!(
        failures.is_empty(),
        "{} 组不一致：\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn pieces_follow_regex_branches() {
    let split = |text| pretokenize::pieces(text).collect::<Vec<_>>();
    assert_eq!(
        split("hello   world  \n\n x"),
        ["hello", "  ", " world", "  \n\n", " x"]
    );
    assert_eq!(split("IT'S it'ſ"), ["IT'S", " it'ſ"]);
    assert_eq!(split("12345"), ["123", "45"]);
    assert_eq!(split("a!!/\n/b"), ["a", "!!/\n/", "b"]);
    assert_eq!(split("ABCdef"), ["ABCdef"]);
    assert_eq!(split("\u{301}1"), ["\u{301}", "1"]);
}

// 本机大样本对照：TOKENIZER_SAMPLE 指向 tokenizer_fixture.py rollout 的输出。
#[test]
#[ignore]
fn local_sample() {
    use std::io::BufRead;
    let path = std::env::var("TOKENIZER_SAMPLE").expect("需要 TOKENIZER_SAMPLE");
    let file = std::io::BufReader::new(std::fs::File::open(&path).expect("打开样本失败"));
    let (mut cases, mut matched, mut tokens) = (0usize, 0usize, 0usize);
    for line in file.lines() {
        let case: Value =
            serde_json::from_str(&line.expect("读取样本失败")).expect("样本不是 JSON");
        let text = case["text"].as_str().unwrap();
        let n = number(&case["count"]);
        let hash = u64::from_str_radix(case["hash"].as_str().unwrap(), 16).unwrap();
        let encoded = encode(text);
        cases += 1;
        tokens += n;
        if encoded.len() == n && fnv(FNV_OFFSET, &encoded) == hash && count(text) == n {
            matched += 1;
        } else {
            eprintln!(
                "第 {cases} 条不一致：预期 {n} 个 token，实际 {}",
                encoded.len()
            );
        }
    }
    eprintln!("样本 {cases} 条，共 {tokens} 个 token，一致 {matched} 条");
    assert_eq!(matched, cases);
}
