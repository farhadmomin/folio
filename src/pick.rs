//! Choosing pages: all, current or a typed range, then odd or even only.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum From {
    All,
    Current,
    Range,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Subset {
    Every,
    Odd,
    Even,
}

#[derive(Clone, Debug)]
pub struct Pick {
    pub from: From,
    pub range: String,
    pub subset: Subset,
    pub reverse: bool,
}

impl Default for Pick {
    fn default() -> Self {
        Self { from: From::All, range: String::new(), subset: Subset::Every, reverse: false }
    }
}

impl Pick {
    /// Page indexes, counted from 0, in the order they should be used.
    pub fn pages(&self, current: usize, total: usize) -> Result<Vec<usize>, String> {
        let mut v = match self.from {
            From::All => (0..total).collect(),
            From::Current => vec![current],
            From::Range => parse(&self.range, total)?,
        };
        v.retain(|p| match self.subset {
            Subset::Every => true,
            Subset::Odd => p % 2 == 0,
            Subset::Even => p % 2 == 1,
        });
        if self.reverse {
            v.reverse();
        }
        if v.is_empty() {
            return Err("No pages match these choices.".into());
        }
        Ok(v)
    }
}

/// Reads "1-5, 8, 11-". A range may also run backwards, such as "5-1".
fn parse(s: &str, total: usize) -> Result<Vec<usize>, String> {
    let page = |t: &str, open: usize| -> Result<usize, String> {
        let t = t.trim();
        if t.is_empty() {
            return Ok(open);
        }
        match t.parse::<usize>() {
            Ok(n) if (1..=total).contains(&n) => Ok(n),
            Ok(n) => Err(format!("There is no page {n}. This PDF has {total}.")),
            Err(_) => Err(format!("\"{t}\" is not a page number.")),
        }
    };
    let mut out = vec![];
    for part in s.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once(['-', '–']) {
            Some((a, b)) if a.trim().is_empty() && b.trim().is_empty() => {
                return Err("Type pages such as 1-5, 8, 11-".into());
            }
            Some((a, b)) => {
                let (a, b) = (page(a, 1)?, page(b, total)?);
                if a <= b { out.extend(a - 1..b) } else { out.extend((b - 1..a).rev()) }
            }
            None => out.push(page(part, 1)? - 1),
        }
    }
    if out.is_empty() {
        return Err("Type pages such as 1-5, 8, 11-".into());
    }
    Ok(out)
}
