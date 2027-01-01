//! Streaming `store_cache/*.json` title extractor using `serde::de::IgnoredAny`
//! so non-matching catalog entries are skipped without building a DOM tree.

use std::collections::{HashMap, HashSet};

macro_rules! ignore_scalars {
    ($ret:expr) => {
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok($ret)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok($ret)
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok($ret)
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok($ret)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok($ret)
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok($ret)
        }
    };
}

struct OptStr(Option<String>);

impl<'de> serde::Deserialize<'de> for OptStr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = OptStr;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any json value")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptStr(Some(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptStr(Some(v)))
            }
            ignore_scalars!(OptStr(None));
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut s: A,
            ) -> Result<Self::Value, A::Error> {
                while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptStr(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<Self::Value, A::Error> {
                while m
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(OptStr(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct TitleEntrySeed<'a> {
    needed: Option<&'a HashSet<&'a str>>,
    out: &'a mut HashMap<String, String>,
}

impl<'de> serde::de::DeserializeSeed<'de> for TitleEntrySeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        struct V<'a> {
            needed: Option<&'a HashSet<&'a str>>,
            out: &'a mut HashMap<String, String>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
            type Value = ();
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a store cache entry")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                let (mut app_name, mut app_name_alt, mut id, mut title) = (None, None, None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "app_name" => app_name = map.next_value::<OptStr>()?.0,
                        "appName" => app_name_alt = map.next_value::<OptStr>()?.0,
                        "id" => id = map.next_value::<OptStr>()?.0,
                        "title" => title = map.next_value::<OptStr>()?.0,
                        _ => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                let Some(app) = app_name
                    .or(app_name_alt)
                    .or(id)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(());
                };
                if self.needed.is_some_and(|set| !set.contains(app.as_str())) {
                    return Ok(());
                }
                if let Some(t) = title.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                    self.out.insert(app, t);
                }
                Ok(())
            }
            ignore_scalars!(());
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
                Ok(())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut s: A) -> Result<(), A::Error> {
                while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(())
            }
        }
        d.deserialize_any(V {
            needed: self.needed,
            out: self.out,
        })
    }
}

struct OptTitleSeqSeed<'a> {
    needed: Option<&'a HashSet<&'a str>>,
}

impl<'de> serde::de::DeserializeSeed<'de> for OptTitleSeqSeed<'_> {
    type Value = Option<HashMap<String, String>>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            needed: Option<&'a HashSet<&'a str>>,
        }
        impl<'de> serde::de::Visitor<'de> for V<'_> {
            type Value = Option<HashMap<String, String>>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an optional array of store cache entries")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = HashMap::with_capacity(self.needed.map_or(0, HashSet::len));
                while seq
                    .next_element_seed(TitleEntrySeed {
                        needed: self.needed,
                        out: &mut out,
                    })?
                    .is_some()
                {}
                Ok(Some(out))
            }
            ignore_scalars!(None);
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<Self::Value, A::Error> {
                while m
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(None)
            }
        }
        d.deserialize_any(V {
            needed: self.needed,
        })
    }
}

pub(super) fn store_cache_titles_inner(
    text: &str,
    needed: Option<&HashSet<&str>>,
) -> HashMap<String, String> {
    struct RootVisitor<'a> {
        needed: Option<&'a HashSet<&'a str>>,
    }
    impl<'de> serde::de::Visitor<'de> for RootVisitor<'_> {
        type Value = HashMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a store cache object or array")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = HashMap::with_capacity(self.needed.map_or(0, HashSet::len));
            while seq
                .next_element_seed(TitleEntrySeed {
                    needed: self.needed,
                    out: &mut out,
                })?
                .is_some()
            {}
            Ok(out)
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let (mut games, mut library) = (None, None);
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "games" => {
                        games = map.next_value_seed(OptTitleSeqSeed {
                            needed: self.needed,
                        })?;
                    }
                    "library" if games.is_none() => {
                        library = map.next_value_seed(OptTitleSeqSeed {
                            needed: self.needed,
                        })?;
                    }
                    _ => {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            Ok(games.or(library).unwrap_or_default())
        }
    }
    let mut de = serde_json::Deserializer::from_str(text);
    match serde::Deserializer::deserialize_any(&mut de, RootVisitor { needed }) {
        Ok(out) if de.end().is_ok() => out,
        _ => HashMap::new(),
    }
}
