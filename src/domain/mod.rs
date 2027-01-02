//! Business domains: operator/enemy/stage/item/story/artwork.

pub mod artwork;
pub mod building;
pub mod datasets;
pub mod enemy;
mod enemy_cache;
pub mod enemy_db;
mod enemy_stage_stats;
pub mod enemy_stats;
pub mod item;
pub mod level_parser;
pub mod messages;
pub mod modes;
pub mod operator;
pub mod operator_stats;
pub mod search;
pub mod skill;
pub mod stage;
pub mod stage_enemy;
pub mod story;
pub mod view;

mod skill_data;

/// Return the same slice as a full sort when the comparator includes a
/// unique ID tie-breaker. Only the requested page needs to be sorted.
fn sorted_page<T>(
    entries: &mut [T],
    offset: i64,
    limit: i64,
    compare: impl Fn(&T, &T) -> std::cmp::Ordering,
) -> &[T] {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    if start >= entries.len() {
        return &[];
    }
    if start > 0 {
        entries.select_nth_unstable_by(start - 1, &compare);
    }
    let tail = &mut entries[start..];
    let count = usize::try_from(limit).unwrap_or(0).min(tail.len());
    if count < tail.len() {
        tail.select_nth_unstable_by(count, &compare);
    }
    let page = &mut tail[..count];
    page.sort_unstable_by(compare);
    page
}

#[cfg(test)]
mod tests {
    #[test]
    fn sorted_pages_match_full_sort_with_ties_and_extreme_offsets() {
        let rows: Vec<_> = (0..257).rev().map(|id| (id % 5, id)).collect();
        let mut sorted = rows.clone();
        sorted.sort();
        for offset in [0, 1, 23, 255, 256, 257, i64::MAX] {
            for limit in [1, 10, 200] {
                let mut filtered = rows.clone();
                let expected = sorted
                    .iter()
                    .skip(offset as usize)
                    .take(limit as usize)
                    .copied()
                    .collect::<Vec<_>>();
                assert_eq!(
                    super::sorted_page(&mut filtered, offset, limit, Ord::cmp),
                    expected
                );
            }
        }
    }
}
