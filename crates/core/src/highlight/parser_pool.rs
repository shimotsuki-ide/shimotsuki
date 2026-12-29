//! Parser instance pool: one reusable `tree_sitter::Parser` per language.
//!
//! A `Parser` owns mutable parsing state, so it must be created on demand and
//! then reused instead of being rebuilt for every highlight request.
//!
//! The pool also owns the **life cycle** of the instances: the number of
//! instances that stay alive at the same time is bounded, the least recently
//! used instance is evicted first and a language switch releases the
//! instances of the old language. Grammars are process wide read only static
//! data, so only the mutable parse state is accounted for.

use std::collections::HashMap;

use tree_sitter::{LanguageError, Parser};

use crate::highlight::language::{HighlightLanguage, LanguageRegistry};

/// A pool of reusable parsers, keyed by language.
///
/// The pool keeps at most one parser per language. Grammars are process wide
/// read-only static data, so a parser only holds the mutable parse state.
#[derive(Default)]
pub struct ParserPool {
    /// Parsers are boxed so that the address of a cached parser stays stable
    /// even when the map rehashes and grows.
    parsers: HashMap<HighlightLanguage, Box<Parser>>,
    /// The languages that are alive, **most recently used first**.
    ///
    /// The order is the eviction order: the last entry is the least recently
    /// used instance and therefore the first candidate for eviction.
    order: Vec<HighlightLanguage>,
    /// The upper bound of the number of alive instances.
    ///
    /// The default is unlimited: the limit belongs to the degradation policy
    /// of the highlight module and is injected by the engine. The pool on its
    /// own never drops an instance the caller still holds.
    max_live: usize,
}

impl ParserPool {
    /// Create an empty pool.
    pub fn new() -> Self {
        ParserPool {
            parsers: HashMap::new(),
            order: Vec::new(),
            max_live: usize::MAX,
        }
    }

    /// Borrow the parser of a language.
    ///
    /// On a cache miss a new parser is created and cached. On a cache hit the
    /// existing parser is reused and its parse state is reset by re-binding
    /// the language, which keeps the reuse invariant observable: two calls for
    /// the same language return the very same parser instance.
    ///
    /// The call marks the language as the most recently used one.
    pub fn parser(&mut self, lang: HighlightLanguage) -> Result<&mut Parser, LanguageError> {
        if !self.parsers.contains_key(&lang) {
            let parser = LanguageRegistry::create_parser(lang)?;
            self.parsers.insert(lang, Box::new(parser));
            self.order.push(lang);
        }
        self.touch(lang);
        let parser = self
            .parsers
            .get_mut(&lang)
            .expect("parser was just inserted or is present");
        // Re-binding the language resets the parse state of the reused parser.
        parser.set_language(&lang.grammar())?;
        Ok(parser)
    }

    /// The number of languages currently cached (sampled by the memory gate of
    /// the large file degradation sub-requirement).
    pub fn cached_languages(&self) -> usize {
        self.parsers.len()
    }

    /// The number of parser instances that are alive.
    pub fn live_count(&self) -> usize {
        self.parsers.len()
    }

    /// The languages that are alive, most recently used first.
    pub fn live_languages(&self) -> Vec<HighlightLanguage> {
        self.order.clone()
    }

    /// The upper bound of the number of alive instances.
    pub fn max_live(&self) -> usize {
        self.max_live
    }

    /// Change the upper bound of the number of alive instances.
    ///
    /// The instances that exceed the new bound are evicted immediately, the
    /// least recently used one first.
    pub fn set_max_live(&mut self, max_live: usize) {
        self.max_live = max_live;
        self.evict_lru(None);
    }

    /// Evict the least recently used instances until the number of alive
    /// instances is within the bound.
    ///
    /// The language in `keep` is **never** evicted: it is the language of the
    /// document that is currently open.
    pub fn evict_lru(&mut self, keep: Option<HighlightLanguage>) {
        while self.parsers.len() > self.max_live {
            let Some(candidate) = self.order.last().copied() else {
                break;
            };
            if Some(candidate) == keep {
                // The kept language is the last one that may stay; the
                // eviction stops here instead of dropping the language of
                // the open document.
                break;
            }
            self.order.pop();
            self.parsers.remove(&candidate);
        }
    }

    /// Release every instance except the one of `keep`.
    ///
    /// The call is the language switch: the instances of the old language
    /// hold parse state that nobody needs any more.
    pub fn release_all_but(&mut self, keep: Option<HighlightLanguage>) {
        let released: Vec<HighlightLanguage> = self
            .order
            .iter()
            .copied()
            .filter(|language| Some(*language) != keep)
            .collect();
        for language in released {
            self.parsers.remove(&language);
        }
        self.order.retain(|language| Some(*language) == keep);
    }

    /// Mark a language as the most recently used one.
    fn touch(&mut self, lang: HighlightLanguage) {
        if let Some(index) = self.order.iter().position(|other| *other == lang) {
            self.order.remove(index);
        }
        self.order.insert(0, lang);
    }
}
