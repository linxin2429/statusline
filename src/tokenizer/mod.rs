// o200k_base 分词，结果与 tiktoken 0.12.0 的 encode_ordinary 一致。
// 词表由 build.rs 生成：按 token 字节序排序的拼接字节、起始偏移（N+1 项）和 rank，偏移与 rank 为 u32 LE。

mod pretokenize;
#[cfg(test)]
mod tests;

static BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_bytes.bin"));
static OFFSETS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_offsets.bin"));
static RANKS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/o200k_ranks.bin"));

fn word(table: &[u8], index: usize) -> u32 {
    let at = index * 4;
    u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]])
}

fn rank(piece: &[u8]) -> Option<u32> {
    let (mut lo, mut hi) = (0, RANKS.len() / 4);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let token = &BYTES[word(OFFSETS, mid) as usize..word(OFFSETS, mid + 1) as usize];
        match token.cmp(piece) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(word(RANKS, mid)),
        }
    }
    None
}

// tiktoken 的 _byte_pair_merge：parts 每项为（段起点，该段与后一段合并后的 rank），
// 反复合并 rank 最小且最靠左的一对。结束后相邻起点之间即各个 token。
fn byte_pair_merge(piece: &[u8], parts: &mut Vec<(usize, u32)>) {
    let pair_rank = |parts: &[(usize, u32)], i: usize| {
        if i + 3 < parts.len() {
            rank(&piece[parts[i].0..parts[i + 3].0]).unwrap_or(u32::MAX)
        } else {
            u32::MAX
        }
    };
    parts.clear();
    let mut min = (u32::MAX, usize::MAX);
    for i in 0..piece.len() - 1 {
        let r = rank(&piece[i..i + 2]).unwrap_or(u32::MAX);
        if r < min.0 {
            min = (r, i);
        }
        parts.push((i, r));
    }
    parts.push((piece.len() - 1, u32::MAX));
    parts.push((piece.len(), u32::MAX));
    while min.0 != u32::MAX {
        let i = min.1;
        if i > 0 {
            parts[i - 1].1 = pair_rank(parts, i - 1);
        }
        parts[i].1 = pair_rank(parts, i);
        parts.remove(i + 1);
        min = (u32::MAX, usize::MAX);
        for (i, &(_, r)) in parts[..parts.len() - 1].iter().enumerate() {
            if r < min.0 {
                min = (r, i);
            }
        }
    }
}

pub fn count(text: &str) -> usize {
    let mut parts = Vec::new();
    pretokenize::pieces(text)
        .map(|piece| {
            let piece = piece.as_bytes();
            if rank(piece).is_some() {
                1
            } else {
                byte_pair_merge(piece, &mut parts);
                parts.len() - 1
            }
        })
        .sum()
}

pub fn encode(text: &str) -> Vec<u32> {
    let mut tokens = Vec::new();
    let mut parts = Vec::new();
    for piece in pretokenize::pieces(text) {
        let piece = piece.as_bytes();
        if let Some(r) = rank(piece) {
            tokens.push(r);
            continue;
        }
        byte_pair_merge(piece, &mut parts);
        tokens.extend(
            parts
                .windows(2)
                .map(|w| rank(&piece[w[0].0..w[1].0]).expect("合并结果是词表中的 token")),
        );
    }
    tokens
}
