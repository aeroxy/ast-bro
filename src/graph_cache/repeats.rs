//! Text the graph repeats, written to `graph.bin` once.
//!
//! An edge names its caller, its target and its candidates in full, so the
//! same qns and the same candidate lists come up again and again: spelled
//! out each time they made most of a large project's cache, which every
//! query reads. Inside [`writing`] and [`reading`] the first use of one is
//! written in full and every later one as its number, and a read shares
//! what it has read. Outside of them they serialize as plain values.
//!
//! The numbers live in thread-locals because serde passes a `Serialize`
//! impl nothing but the serializer. The cache is written and read in one
//! order on one thread, so both sides count alike.

use crate::calls::graph::{Candidates, Qn};
use serde::de::{Error, SeqAccess, Visitor};
use serde::ser::SerializeTuple;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread::LocalKey;

#[derive(Default)]
struct Written {
  qns: HashMap<Qn, u32>,
  lists: HashMap<Arc<[Qn]>, u32>,
  /// The lists by address, so a shared one is not compared name by name for
  /// every edge. The graph being written keeps them alive.
  lists_at: HashMap<*const Qn, u32>,
}

struct Read {
  qns: Vec<Qn>,
  /// The empty list, which most edges have, and then the written ones.
  lists: Vec<Candidates>,
}

thread_local! {
  static WRITTEN: RefCell<Option<Written>> = const { RefCell::new(None) };
  static READ: RefCell<Option<Read>> = const { RefCell::new(None) };
}

type Table<T> = &'static LocalKey<RefCell<Option<T>>>;

/// Puts back what a table held before. On a panic too: the MCP server
/// catches one and goes on, and the same thread then writes its answers.
struct Restore<T: 'static>(Table<T>, Option<T>);

impl<T> Drop for Restore<T> {
  fn drop(&mut self) {
    self.0.set(self.1.take());
  }
}

/// Run `encode` with repeats written as numbers.
pub(super) fn writing<T>(encode: impl FnOnce() -> T) -> T {
  let _restore = Restore(&WRITTEN, WRITTEN.replace(Some(Written::default())));
  encode()
}

/// Run `decode` on what [`writing`] wrote.
pub(super) fn reading<T>(decode: impl FnOnce() -> T) -> T {
  let read = Read {
    qns: Vec::new(),
    lists: vec![Candidates::default()],
  };
  let _restore = Restore(&READ, READ.replace(Some(read)));
  decode()
}

/// How a value goes to the cache.
enum As {
  /// No cache is being written.
  Plain,
  /// The first time: `0`, then the value.
  First,
  /// Its number, counted from 1.
  Again(u32),
}

fn put<S: Serializer, T: Serialize + ?Sized>(s: S, how: As, value: &T) -> Result<S::Ok, S::Error> {
  match how {
    As::Plain => value.serialize(s),
    As::First => {
      let mut t = s.serialize_tuple(2)?;
      t.serialize_element(&0u32)?;
      t.serialize_element(value)?;
      t.end()
    }
    As::Again(n) => {
      let mut t = s.serialize_tuple(1)?;
      t.serialize_element(&n)?;
      t.end()
    }
  }
}

/// Reads what [`put`] wrote: `Ok` for a new value, `Err` for a number.
struct Repeat<T>(std::marker::PhantomData<T>);

impl<'de, T: Deserialize<'de>> Visitor<'de> for Repeat<T> {
  type Value = Result<T, usize>;

  fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
    f.write_str("a value, or the number of an earlier one")
  }

  fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
    let missing = || A::Error::custom("the cache ends inside a value");
    match seq.next_element::<u32>()?.ok_or_else(missing)? {
      0 => seq.next_element()?.ok_or_else(missing).map(Ok),
      n => Ok(Err(n as usize - 1)),
    }
  }
}

fn take<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
  d: D,
) -> Result<Result<T, usize>, D::Error> {
  d.deserialize_tuple(2, Repeat(std::marker::PhantomData))
}

fn unknown<E: Error>(n: usize) -> E {
  E::custom(format!("the cache names value {n}, which it has not given"))
}

impl Serialize for Qn {
  fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
    let how = WRITTEN.with_borrow_mut(|w| match w {
      None => As::Plain,
      Some(w) => match w.qns.get(self) {
        Some(&n) => As::Again(n),
        None => {
          w.qns.insert(self.clone(), w.qns.len() as u32 + 1);
          As::First
        }
      },
    });
    put(s, how, self.as_str())
  }
}

impl<'de> Deserialize<'de> for Qn {
  fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
    if READ.with_borrow(Option::is_none) {
      return String::deserialize(d).map(Qn::new);
    }
    let read = take::<D, String>(d)?;
    READ.with_borrow_mut(|r| {
      let qns = &mut r.as_mut().expect("still reading").qns;
      match read {
        Ok(text) => {
          qns.push(Qn::new(text));
          Ok(qns[qns.len() - 1].clone())
        }
        Err(n) => qns.get(n).cloned().ok_or_else(|| unknown(n)),
      }
    })
  }
}

impl Serialize for Candidates {
  fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
    let how = WRITTEN.with_borrow_mut(|w| match (w, self.shared()) {
      (None, _) => As::Plain,
      (Some(_), None) => As::Again(1),
      (Some(w), Some(list)) => {
        if let Some(&n) = w.lists_at.get(&list.as_ptr()) {
          As::Again(n)
        } else {
          let next = w.lists.len() as u32 + 2;
          let n = *w.lists.entry(list.clone()).or_insert(next);
          w.lists_at.insert(list.as_ptr(), n);
          if n == next {
            As::First
          } else {
            As::Again(n)
          }
        }
      }
    });
    let list: &[Qn] = self;
    put(s, how, list)
  }
}

impl<'de> Deserialize<'de> for Candidates {
  fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
    if READ.with_borrow(Option::is_none) {
      return Vec::deserialize(d).map(|qns: Vec<Qn>| qns.into());
    }
    let read = take::<D, Vec<Qn>>(d)?;
    READ.with_borrow_mut(|r| {
      let lists = &mut r.as_mut().expect("still reading").lists;
      match read {
        Ok(qns) => {
          lists.push(qns.into());
          Ok(lists[lists.len() - 1].clone())
        }
        Err(n) => lists.get(n).cloned().ok_or_else(|| unknown(n)),
      }
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn list(qns: &[&str]) -> Candidates {
    qns.iter().map(|q| Qn::new(*q)).collect()
  }

  /// Repeats come back as they were, cost a byte or two each, and share
  /// one allocation, whether or not they did when written.
  #[test]
  fn a_repeat_is_written_once_and_read_back_shared() {
    let config = bincode::config::standard();
    let long = "src/some/deeply/nested/module.ts::Emitter::fire";
    let (a, b) = (list(&[long, "b.ts::fire"]), list(&["b.ts::fire", long]));
    let graph = vec![
      (Qn::new(long), a.clone()),
      (Qn::new("c.ts::run"), Candidates::default()),
      (Qn::new(long), a.clone()),
      (Qn::new("b.ts::fire"), b.clone()),
      (Qn::new(long), list(&[long, "b.ts::fire"])),
    ];
    let bytes = writing(|| bincode::serde::encode_to_vec(&graph, config)).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(text.matches("Emitter").count(), 1);
    let (back, _): (Vec<(Qn, Candidates)>, _) =
      reading(|| bincode::serde::decode_from_slice(&bytes, config)).unwrap();
    assert_eq!(format!("{back:?}"), format!("{graph:?}"));
    assert_eq!(back[0].1.as_ptr(), back[2].1.as_ptr());
    assert_eq!(back[0].1.as_ptr(), back[4].1.as_ptr());
    assert!(Arc::ptr_eq(&back[0].0 .0, &back[4].0 .0));
  }

  /// The number of nothing, and a new value with nothing after it.
  #[test]
  fn a_cache_that_does_not_add_up_is_an_error() {
    let config = bincode::config::standard();
    for tag in [7u32, 0] {
      let bytes = bincode::serde::encode_to_vec(tag, config).unwrap();
      assert!(reading(|| bincode::serde::decode_from_slice::<Qn, _>(&bytes, config)).is_err());
      assert!(
        reading(|| bincode::serde::decode_from_slice::<Candidates, _>(&bytes, config)).is_err()
      );
    }
  }

  /// A panic inside either leaves the thread with plain values again.
  #[test]
  fn plain_again_after_a_panic() {
    let qn = Qn::new("a.rs::f");
    let plain = r#""a.rs::f""#;
    let panics = |f: fn()| assert!(std::panic::catch_unwind(f).is_err());
    panics(|| writing(|| panic!("while writing")));
    assert_eq!(serde_json::to_string(&qn).unwrap(), plain);
    panics(|| reading(|| panic!("while reading")));
    assert_eq!(serde_json::from_str::<Qn>(plain).unwrap(), qn);
  }

  /// Outside the cache both are the plain values JSON output shows.
  #[test]
  fn plain_outside_the_cache() {
    let json = serde_json::to_string(&(Qn::new("a.rs::f"), list(&["b.rs::f"]))).unwrap();
    assert_eq!(json, r#"["a.rs::f",["b.rs::f"]]"#);
  }
}
