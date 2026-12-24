pub mod admin;
pub mod arbitrators;
pub mod deals;
pub mod disputes;
pub mod icrc7;
pub mod reliability;

/// Entries a list endpoint returns when the caller sets no `limit`.
const DEFAULT_PAGE_LIMIT: u64 = 50;
/// Most entries a list endpoint returns.
const MAX_PAGE_LIMIT: u64 = 100;

/// The part of a list an endpoint returns, from its optional `offset` and
/// `limit` arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    offset: usize,
    limit: usize,
}

impl Page {
    #[must_use]
    pub fn new(offset: Option<u64>, limit: Option<u64>) -> Self {
        // `usize` has 32 bits on wasm: an offset past it saturates, so it
        // gives an empty page rather than the first one.
        let to_usize = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        Self {
            offset: to_usize(offset.unwrap_or(0)),
            limit: to_usize(limit.unwrap_or(DEFAULT_PAGE_LIMIT).min(MAX_PAGE_LIMIT)),
        }
    }

    /// The entries of `list` on this page.
    pub fn of<T>(self, list: impl IntoIterator<Item = T>) -> Vec<T> {
        list.into_iter()
            .skip(self.offset)
            .take(self.limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn a_page_defaults_to_the_first_fifty_and_never_exceeds_a_hundred() {
        assert_eq!(
            Page::new(None, None).of(0..200),
            (0..50).collect::<Vec<_>>()
        );
        assert_eq!(
            Page::new(None, Some(500)).of(0..200),
            (0..100).collect::<Vec<_>>()
        );
        assert_eq!(Page::new(Some(198), Some(5)).of(0..200), vec![198, 199]);
    }

    #[test]
    fn a_page_past_the_end_is_empty() {
        assert!(Page::new(Some(u64::MAX), None).of(0..200).is_empty());
    }
}
