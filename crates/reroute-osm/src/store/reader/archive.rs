//! Reuse complete gzip members when exporting a snapshot. A page is safe to
//! reuse only if no other run can shadow any key in its inclusive range.
use super::{Overlay, Page, Reader, RunFile, merged, pages};
use crate::{Key, Keys};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Member<'a> {
    run: usize,
    index: usize,
    file: &'a RunFile,
    page: &'a Page,
}

impl Member<'_> {
    fn same(self, other: Member<'_>) -> Result<bool> {
        if !self.page.hash.is_empty() && !other.page.hash.is_empty() {
            return Ok(self.page.hash == other.page.hash);
        }
        Ok(self.file.source.load(self.page)? == other.file.source.load(other.page)?)
    }
}

/// Connected components of overlapping ID ranges, in key order.
struct Groups<'a> {
    members: Vec<Member<'a>>,
}
impl<'a> Groups<'a> {
    fn iter(&self) -> impl Iterator<Item = &[Member<'a>]> {
        let mut rest = self.members.as_slice();
        std::iter::from_fn(move || {
            let mut last = rest.first()?.page.last;
            let mut n = 1;
            while n < rest.len() && rest[n].page.first <= last {
                last = last.max(rest[n].page.last);
                n += 1;
            }
            let (group, tail) = rest.split_at(n);
            rest = tail;
            Some(group)
        })
    }
    fn isolated(&self) -> impl Iterator<Item = (Key, Member<'a>)> + '_ {
        self.iter()
            .filter(|g| g.len() == 1)
            .map(|g| (g[0].page.first, g[0]))
    }
}

impl Reader {
    fn groups(&self) -> Option<Groups<'_>> {
        let mut members = Vec::new();
        for (run, file) in self.files.iter().enumerate() {
            if file.pages.is_empty() {
                return None;
            }
            members.extend(file.pages.iter().enumerate().map(|(index, page)| Member {
                run,
                index,
                file,
                page,
            }));
        }
        members.sort_unstable_by_key(|m| m.page.first);
        Some(Groups { members })
    }

    pub(super) fn common(&self, other: &Self) -> Result<Keys> {
        let mut skip = Keys::new();
        if let (Some(a), Some(b)) = (self.groups(), other.groups()) {
            let mut candidates = b.isolated().peekable();
            for (key, member) in a.isolated() {
                while candidates.next_if(|(k, _)| *k < key).is_some() {}
                if let Some((_, candidate)) = candidates.next_if(|(k, _)| *k == key)
                    && member.same(candidate)?
                {
                    skip.insert(key);
                }
            }
        }
        Ok(skip)
    }

    /// Consume retained hashes and emit only new members. Remaining hashes are obsolete.
    pub fn publish(
        overlay: &dyn Overlay,
        retained: &mut BTreeSet<String>,
        mut emit: impl FnMut(&Page, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let Some(groups) = overlay.indexed().and_then(Self::groups) else {
            return pages::encode(overlay.records()?, |page, bytes| {
                if !retained.remove(&page.hash) {
                    emit(&page, bytes)?;
                }
                Ok(())
            });
        };
        for group in groups.iter() {
            if let [member] = group {
                if !member.page.hash.is_empty() && retained.remove(&member.page.hash) {
                    continue;
                }
                let bytes = member.file.source.load(member.page)?;
                let mut page = member.page.clone();
                if page.hash.is_empty() {
                    page.set_hash(&bytes);
                }
                if !retained.remove(&page.hash) {
                    emit(&page, &bytes)?;
                }
            } else {
                let mut ranges = BTreeMap::new();
                for m in group {
                    ranges
                        .entry(m.run)
                        .or_insert_with(|| (m.file, Vec::new()))
                        .1
                        .push(m.index);
                }
                let inputs = ranges
                    .into_values()
                    .map(|(file, indices)| file.rows(indices))
                    .collect();
                pages::encode(merged(inputs)?, |page, bytes| {
                    if !retained.remove(&page.hash) {
                        emit(&page, bytes)?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}
