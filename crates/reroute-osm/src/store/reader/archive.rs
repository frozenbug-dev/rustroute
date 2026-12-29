//! Reuse complete gzip members when exporting a snapshot. A page is safe to
//! reuse only if no other run can shadow any key in its inclusive range.
use super::{Cursor, Page, Reader, RunFile, decode, merged, pages};
use crate::{Key, Keys};
use anyhow::{Result, ensure};
use std::io::{self, Read, Write};

#[derive(Clone, Copy)]
struct Member<'a> {
    run: usize,
    file: &'a RunFile,
    page: &'a Page,
}

impl Member<'_> {
    fn cursor(self) -> Cursor {
        Cursor {
            file: self.file.file.clone(),
            current: self.page.offset..self.page.end(),
            spans: Vec::new().into_iter(),
        }
    }
    fn same(self, other: Member<'_>) -> Result<bool> {
        let mut a = self.cursor();
        let mut b = other.cursor();
        if a.current.end - a.current.start != b.current.end - b.current.start {
            return Ok(false);
        }
        let mut left = [0; 8192];
        let mut right = [0; 8192];
        while !a.current.is_empty() {
            let n = a.read(&mut left)?;
            ensure!(n > 0, "truncated change page");
            b.read_exact(&mut right[..n])?;
            if left[..n] != right[..n] {
                return Ok(false);
            }
        }
        Ok(true)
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
            members.extend(file.pages.iter().map(|page| Member { run, file, page }));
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

    pub(super) fn export(&self, mut writer: impl Write) -> Result<()> {
        use super::Overlay;
        let Some(groups) = self.groups().filter(|g| !g.members.is_empty()) else {
            return pages::write(self.records()?, writer);
        };
        for group in groups.iter() {
            if let [member] = group {
                let mut cursor = member.cursor();
                io::copy(&mut cursor, &mut writer)?;
                ensure!(cursor.current.is_empty(), "truncated change page");
            } else {
                // Restore oldest-first order for keys present in multiple runs.
                let mut ranges = std::collections::BTreeMap::new();
                for m in group {
                    ranges
                        .entry(m.run)
                        .or_insert_with(|| m.cursor())
                        .current
                        .end = m.page.end();
                }
                let inputs = ranges
                    .into_values()
                    .map(|c| decode(c, true))
                    .collect::<Result<_>>()?;
                pages::write(merged(inputs)?, &mut writer)?;
            }
        }
        Ok(())
    }
}
