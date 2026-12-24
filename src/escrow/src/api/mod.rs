/// Defines the result of an endpoint: `Ok` with `$ok`, or `Err` with an
/// `EscrowError`. Each endpoint has its own name because a plain `Result`
/// becomes `Result_1`, `Result_2`, ... in the Candid interface, and those
/// names move whenever an endpoint is added. `Ok` is boxed because the views
/// are far larger than the error.
macro_rules! candid_result {
    ($name:ident, $ok:ty) => {
        #[derive(::candid::CandidType, ::candid::Deserialize, Clone, Debug)]
        pub enum $name {
            Ok(Box<$ok>),
            Err($crate::api::deals::errors::EscrowError),
        }

        impl From<Result<$ok, $crate::api::deals::errors::EscrowError>> for $name {
            fn from(result: Result<$ok, $crate::api::deals::errors::EscrowError>) -> Self {
                match result {
                    Ok(v) => Self::Ok(Box::new(v)),
                    Err(e) => Self::Err(e),
                }
            }
        }
    };
}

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

    /// [`Self::of`], ending early at the entry that would take the sum of
    /// `size` past `max`. The first entry always stays, whatever its size, or
    /// the next page could never go past it.
    pub fn of_at_most<T>(
        self,
        list: impl IntoIterator<Item = T>,
        max: usize,
        size: impl Fn(&T) -> usize,
    ) -> Vec<T> {
        let mut total = 0_usize;
        list.into_iter()
            .skip(self.offset)
            .take(self.limit)
            .take_while(|entry| {
                let is_first = total == 0;
                total = total.saturating_add(size(entry));
                is_first || total <= max
            })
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
    fn a_page_ends_before_it_gets_too_big() {
        let page = Page::new(Some(1), Some(3));
        assert_eq!(page.of_at_most([9, 2, 2, 2, 2], 4, |n| *n), vec![2, 2]);
        assert_eq!(page.of_at_most([9, 2, 2, 2, 2], 6, |n| *n), vec![2, 2, 2]);
        assert_eq!(page.of_at_most([9, 7, 2, 2, 2], 4, |n| *n), vec![7]);
    }

    #[test]
    fn a_page_past_the_end_is_empty() {
        assert!(Page::new(Some(u64::MAX), None).of(0..200).is_empty());
    }
}
