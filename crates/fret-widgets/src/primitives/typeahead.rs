#[derive(Debug, Default)]
pub(super) struct Typeahead {
    prefix: String,
    at: f64,
}

impl Typeahead {
    pub(super) fn find<'a>(
        &mut self,
        key: &str,
        now: f64,
        current: Option<usize>,
        labels: impl Iterator<Item = (usize, &'a str)>,
    ) -> Option<usize> {
        const TIMEOUT: f64 = 0.7;
        if now - self.at >= TIMEOUT {
            self.prefix.clear();
        }
        self.at = now;
        let repeated = self
            .prefix
            .chars()
            .eq(key.chars().flat_map(char::to_lowercase));
        let refining = !self.prefix.is_empty() && !repeated;
        if !repeated {
            self.prefix.extend(key.chars().flat_map(char::to_lowercase));
        }
        let prefix_len = self.prefix.chars().count();
        let mut first = None;
        for (index, label) in labels {
            if !label
                .trim_start()
                .chars()
                .flat_map(char::to_lowercase)
                .take(prefix_len)
                .eq(self.prefix.chars())
            {
                continue;
            }
            if refining && current == Some(index)
                || !refining && current.is_none_or(|current| index > current)
            {
                return Some(index);
            }
            first.get_or_insert(index);
        }
        first
    }
}
