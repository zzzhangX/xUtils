use std::ops::Range;

#[derive(Default)]
pub struct ResultSearch {
    pub query: String,
    offsets: Vec<usize>,
    active: usize,
    reveal: bool,
}

impl ResultSearch {
    pub fn rebuild(&mut self, text: &str) {
        self.clear_matches();
        if !self.query.is_empty() {
            // 保存完整结果中的字节位置，折叠或虚拟滚动不会改变匹配编号。
            self.offsets
                .extend(text.match_indices(&self.query).map(|(start, _)| start));
            self.reveal = !self.offsets.is_empty();
        }
    }

    pub fn clear_matches(&mut self) {
        self.offsets.clear();
        self.active = 0;
        self.reveal = false;
    }

    pub fn position(&self) -> Option<(usize, usize)> {
        (!self.offsets.is_empty()).then_some((self.active + 1, self.offsets.len()))
    }

    pub fn reveal_current(&mut self) {
        self.reveal = !self.offsets.is_empty();
    }

    pub fn step(&mut self, backwards: bool) {
        let count = self.offsets.len();
        if count != 0 {
            self.active = if backwards {
                (self.active + count - 1) % count
            } else {
                (self.active + 1) % count
            };
            self.reveal = true;
        }
    }

    pub fn take_reveal(&mut self) -> Option<Range<usize>> {
        if !std::mem::take(&mut self.reveal) {
            return None;
        }
        let &start = self.offsets.get(self.active)?;
        Some(start..start + self.query.len())
    }

    pub fn hits_in(&self, bytes: Range<usize>) -> impl Iterator<Item = (Range<usize>, bool)> + '_ {
        let length = self.query.len();
        let first = if bytes.is_empty() {
            self.offsets.len()
        } else {
            self.offsets
                .partition_point(|&start| start + length <= bytes.start)
        };
        self.offsets[first..]
            .iter()
            .take_while(move |&&start| start < bytes.end)
            .enumerate()
            .map(move |(index, &start)| {
                (
                    start.max(bytes.start)..(start + length).min(bytes.end),
                    first + index == self.active,
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_matches_and_keeps_utf8_byte_ranges() {
        let mut search = ResultSearch {
            query: "中🙂".into(),
            ..Default::default()
        };
        search.rebuild("a中🙂-中🙂");
        assert_eq!(search.position(), Some((1, 2)));
        assert_eq!(search.take_reveal(), Some(1..8));
        assert_eq!(search.take_reveal(), None);
        search.step(true);
        assert_eq!(search.take_reveal(), Some(9..16));
        assert_eq!(
            search.hits_in(4..12).collect::<Vec<_>>(),
            [(4..8, false), (9..12, true)]
        );
        search.step(false);
        assert_eq!(search.position(), Some((1, 2)));
        search.rebuild("新结果");
        assert_eq!(search.position(), None);
        assert_eq!(search.take_reveal(), None);
    }
}
