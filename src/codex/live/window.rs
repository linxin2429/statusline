// 速率窗口：保留最近 5 秒的消息增量，停顿 2 秒后重新开始计时。
use std::collections::VecDeque;

const WINDOW: f64 = 5.0;
const PAUSE: f64 = 2.0;
pub(crate) const MIN_SAMPLE: f64 = 1.0;

#[derive(Default)]
pub(super) struct Window {
    parts: VecDeque<(f64, String)>,
    first: Option<f64>,
}

impl Window {
    fn trim(&mut self, now: f64) {
        if self.parts.back().is_some_and(|(at, _)| now - at >= PAUSE) {
            self.parts.clear();
            self.first = None;
        }
        while self.parts.front().is_some_and(|(at, _)| *at <= now - WINDOW) {
            self.parts.pop_front();
        }
    }

    pub(super) fn add(&mut self, now: f64, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.trim(now);
        self.first.get_or_insert(now);
        self.parts.push_back((now, delta.to_owned()));
    }

    // 增量边界并非 token 边界。每次刷新只对窗口内的拼接文本分词一次。
    pub(super) fn sample(&mut self, now: f64) -> Option<(String, f64)> {
        self.trim(now);
        let first = self.first.filter(|first| now - first >= MIN_SAMPLE)?;
        Some((self.parts.iter().map(|(_, text)| text.as_str()).collect(), WINDOW.min(now - first)))
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> String {
        self.parts.iter().map(|(_, text)| text.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_five_seconds() {
        let mut window = Window::default();
        window.add(0.0, &" fast".repeat(50));
        assert!(window.sample(0.99).is_none());
        assert_eq!(window.sample(1.0).unwrap().1, 1.0);
        for second in 1..6 {
            window.add(second as f64, &" test".repeat(10));
        }
        let (text, duration) = window.sample(5.0).unwrap();
        assert_eq!((text, duration), (" test".repeat(50), 5.0));
        assert!(window.sample(7.0).is_none());
    }

    #[test]
    fn window_pause_starts_new_sample() {
        let mut window = Window::default();
        window.add(0.0, "old");
        window.add(2.01, "new");
        assert!(window.sample(2.3).is_none());
        assert_eq!(window.sample(3.1).unwrap().0, "new");
    }

    #[test]
    fn window_ignores_empty_delta() {
        let mut window = Window::default();
        window.add(0.0, "");
        assert!(window.first.is_none());
    }
}
