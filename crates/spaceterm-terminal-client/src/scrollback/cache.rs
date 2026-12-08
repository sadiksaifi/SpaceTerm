//! The Scrollback rows one client holds for one Pane, keyed by absolute history position.
use super::row::CachedRow;
use super::{DecodedPage, History};
use spaceterm_protocol::protocol::limits::{
    FIRST_PAGE_ROWS, MAX_CACHED_ROWS, MAX_PAGE_ROWS, MAX_PAGES_IN_FLIGHT,
};
use std::collections::BTreeMap;
use std::ops::Range;

/// One `Operation::ScrollbackPage` this cache asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    session: [u8; 32],
    pub epoch: u64,
    pub start: u64,
    pub rows: u16,
}

impl PageRequest {
    fn range(self) -> Range<u64> {
        self.start..self.start + u64::from(self.rows)
    }
}

pub(super) struct ScrollbackCache<L, C> {
    /// The Terminal Session whose history the rows belong to.
    session: Option<[u8; 32]>,
    history: History,
    rows: BTreeMap<u64, CachedRow<L, C>>,
    /// Unanswered pages for this session, including across epochs and connections. They each
    /// count toward the in-flight limit until their replies settle them.
    in_flight: Vec<PageRequest>,
    /// Positions the server answered for the current history without their rows: a refused or
    /// shortened page. They are not asked for again until a frame reports different history or a
    /// new copy asks for them. Rows the cache dropped are not among them, so they are asked for
    /// again when a reader needs them.
    refused: Vec<Range<u64>>,
    /// Whether this epoch already asked for a page. The first page is smaller, so the rows above
    /// the screen arrive sooner.
    requested: bool,
    /// Requests in flight when their connection ended. Their replies settle them, and a
    /// refusal among them refuses nothing.
    abandoned: Vec<PageRequest>,
}

impl<L, C> Default for ScrollbackCache<L, C> {
    fn default() -> Self {
        Self {
            session: None,
            history: History::default(),
            rows: BTreeMap::new(),
            in_flight: Vec::new(),
            refused: Vec::new(),
            requested: false,
            abandoned: Vec::new(),
        }
    }
}

impl<L, C> ScrollbackCache<L, C> {
    /// Binds the cache to a channel's Terminal Session. Another session's rows are discarded.
    /// Returns whether the session is unchanged.
    pub(super) fn attach(&mut self, session: [u8; 32]) -> bool {
        let same = self.session == Some(session);
        if !same {
            self.clear();
            self.history = History::default();
            self.in_flight.clear();
            self.abandoned.clear();
            self.session = Some(session);
        }
        same
    }

    /// Applies a frame's history. A new epoch discards every row; otherwise rows that were
    /// discarded at the top, or that moved back onto the screen, leave the cache. Returns whether
    /// the epoch is unchanged.
    pub(super) fn observe(&mut self, history: History) -> bool {
        let same = history.epoch == self.history.epoch;
        if !same {
            self.clear();
        }
        if history != self.history {
            self.refused.clear();
        }
        self.history = history;
        let retained = history.oldest..history.total;
        self.rows.retain(|position, _| retained.contains(position));
        same
    }

    pub(super) fn history(&self) -> History {
        self.history
    }

    pub(super) fn get(&self, position: u64) -> Option<&CachedRow<L, C>> {
        self.rows.get(&position)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Adds rows the server reported for consecutive positions from `start`, keeping only
    /// retained positions. When the cache is full, rows outside `keep` leave, farthest from
    /// `focus` first.
    fn insert(
        &mut self,
        start: u64,
        rows: impl IntoIterator<Item = CachedRow<L, C>>,
        keep: &[Range<u64>],
        focus: u64,
    ) {
        let retained = self.history.oldest..self.history.total;
        for (position, row) in (start..).zip(rows) {
            if retained.contains(&position) {
                self.rows.insert(position, row);
            }
        }
        self.evict(keep, focus);
    }

    /// Settles a page this cache asked for. A page still in flight can fill rows only for the
    /// current session and epoch. A page that starts later than asked shows the server discarded
    /// the rows before it. Rows the page fills that leave the cache at once, because `keep`
    /// leaves no room for them, can be asked for again. Returns the positions the reply refused.
    pub(super) fn page(
        &mut self,
        request: PageRequest,
        page: Option<DecodedPage<L, C>>,
        keep: &[Range<u64>],
        focus: u64,
    ) -> Vec<Range<u64>> {
        let Some(index) = self.in_flight.iter().position(|sent| *sent == request) else {
            return Vec::new();
        };
        self.in_flight.swap_remove(index);
        let abandoned = self
            .abandoned
            .iter()
            .position(|sent| *sent == request)
            .map(|index| self.abandoned.swap_remove(index))
            .is_some();
        if request.epoch != self.history.epoch {
            return Vec::new();
        }
        let Some((_, start, rows)) = page.filter(|(epoch, _, _)| *epoch == self.history.epoch)
        else {
            if abandoned {
                return Vec::new();
            }
            self.refused.push(request.range());
            return vec![request.range()];
        };
        let delivered = start..start.saturating_add(rows.len() as u64);
        let refused = subtract(request.range(), std::slice::from_ref(&delivered));
        self.refused.extend(refused.iter().cloned());
        if start > request.start && start > self.history.oldest {
            self.history.oldest = start.min(self.history.total);
            let oldest = self.history.oldest;
            self.rows.retain(|position, _| *position >= oldest);
        }
        self.insert(start, rows, keep, focus);
        refused
    }

    /// Whether the server answered `position` without its row, so waiting for it is futile.
    pub(super) fn refused(&self, position: u64) -> bool {
        !self.rows.contains_key(&position)
            && self.refused.iter().any(|range| range.contains(&position))
    }

    /// Lets the positions in `range` be asked for again, as a new copy does.
    pub(super) fn forget_refused(&mut self, range: Range<u64>) {
        self.refused = std::mem::take(&mut self.refused)
            .into_iter()
            .flat_map(|refused| subtract(refused, std::slice::from_ref(&range)))
            .collect();
    }

    /// Forgets every request still in flight, whose replies reach a connection that ended.
    pub(super) fn forget_in_flight(&mut self) {
        self.in_flight.clear();
        self.abandoned.clear();
    }

    /// Marks the requests in flight as sent on a connection that ended. They count toward the
    /// in-flight limit until their replies settle them, and a refusal among them is not kept.
    pub(super) fn abandon_in_flight(&mut self) {
        self.abandoned.clone_from(&self.in_flight);
    }

    /// Forgets requests that were never sent, leaving their rows available to request again.
    pub(super) fn unsent(&mut self, requests: &[PageRequest]) {
        for request in requests {
            if let Some(index) = self.in_flight.iter().position(|sent| sent == request) {
                self.in_flight.swap_remove(index);
            }
            if let Some(index) = self.abandoned.iter().position(|sent| sent == request) {
                self.abandoned.swap_remove(index);
            }
        }
    }

    /// Whether every retained position in `range` is cached.
    pub(super) fn covers(&self, range: Range<u64>) -> bool {
        let range = self.retained(range);
        self.rows.range(range.clone()).count() as u64 == range.end - range.start
    }

    /// Pages to ask for so the retained positions in `wanted` become cached, nearest to `focus`
    /// first, within the in-flight limit.
    pub(super) fn request(&mut self, wanted: &[Range<u64>], focus: u64) -> Vec<PageRequest> {
        let Some(session) = self.session else {
            return Vec::new();
        };
        // Adjacent ranges join, so a page can span them.
        let mut joined = wanted.to_vec();
        joined.sort_by_key(|range| range.start);
        let mut wanted: Vec<Range<u64>> = Vec::with_capacity(joined.len());
        for range in joined {
            match wanted.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => wanted.push(range),
            }
        }
        let mut missing = Vec::new();
        for wanted in wanted {
            let wanted = self.retained(wanted);
            let mut cursor = wanted.start;
            for position in self
                .rows
                .range(wanted.clone())
                .map(|(position, _)| *position)
            {
                if position > cursor {
                    missing.push(cursor..position);
                }
                cursor = position + 1;
            }
            if cursor < wanted.end {
                missing.push(cursor..wanted.end);
            }
        }
        let epoch = self.history.epoch;
        let asked = self
            .in_flight
            .iter()
            .filter(|sent| sent.epoch == epoch)
            .map(|sent| sent.range())
            .chain(self.refused.iter().cloned())
            .collect::<Vec<_>>();
        let missing = missing
            .into_iter()
            .flat_map(|run| subtract(run, &asked))
            .collect::<Vec<_>>();
        let distance = |run: &Range<u64>| {
            if focus < run.start {
                run.start - focus
            } else {
                focus.saturating_sub(run.end - 1)
            }
        };
        let mut runs = missing;
        runs.sort_by_key(distance);
        let mut requests = Vec::new();
        for mut run in runs {
            while !run.is_empty() && self.in_flight.len() < MAX_PAGES_IN_FLIGHT {
                let size = u64::from(if self.requested {
                    MAX_PAGE_ROWS
                } else {
                    FIRST_PAGE_ROWS
                });
                // Carve from the end nearest the reader, so the rows it shows arrive first.
                let page = if focus < run.end {
                    run.start..(run.start + size).min(run.end)
                } else {
                    run.end.saturating_sub(size).max(run.start)..run.end
                };
                if page.start == run.start {
                    run.start = page.end;
                } else {
                    run.end = page.start;
                }
                let request = PageRequest {
                    session,
                    epoch: self.history.epoch,
                    start: page.start,
                    rows: u16::try_from(page.end - page.start).unwrap_or(MAX_PAGE_ROWS),
                };
                self.requested = true;
                self.in_flight.push(request);
                requests.push(request);
            }
        }
        requests
    }

    fn retained(&self, range: Range<u64>) -> Range<u64> {
        let start = range.start.max(self.history.oldest);
        start..range.end.min(self.history.total).max(start)
    }

    /// Drops rows outside `keep` until at most [`MAX_CACHED_ROWS`] remain, farthest from `focus`
    /// first. Readers keep no more than that many rows, so the rows they need always stay.
    fn evict(&mut self, keep: &[Range<u64>], focus: u64) {
        let excess = self.rows.len().saturating_sub(MAX_CACHED_ROWS);
        if excess == 0 {
            return;
        }
        let candidates = self
            .rows
            .keys()
            .copied()
            .filter(|position| !keep.iter().any(|range| range.contains(position)))
            .collect::<Vec<_>>();
        // Positions are ordered, so the one farthest from `focus` is always at an end.
        let (mut front, mut back) = (0, candidates.len());
        for _ in 0..excess {
            if front == back {
                break;
            }
            let (first, last) = (candidates[front], candidates[back - 1]);
            let position = if focus.abs_diff(first) >= focus.abs_diff(last) {
                front += 1;
                first
            } else {
                back -= 1;
                last
            };
            self.rows.remove(&position);
        }
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.refused.clear();
        self.requested = false;
    }
}

/// The parts of `run` that no range of `asked` covers.
pub(super) fn subtract(run: Range<u64>, asked: &[Range<u64>]) -> Vec<Range<u64>> {
    let mut parts = vec![run];
    for sent in asked {
        let sent = sent.clone();
        parts = parts
            .into_iter()
            .flat_map(|part| {
                if sent.end <= part.start || part.end <= sent.start {
                    return vec![part];
                }
                [part.start..sent.start, sent.end..part.end]
                    .into_iter()
                    .filter(|piece| piece.start < piece.end)
                    .collect()
            })
            .collect();
    }
    parts
}
