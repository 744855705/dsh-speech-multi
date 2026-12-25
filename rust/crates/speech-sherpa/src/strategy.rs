//! Family strategies aligned with `src/models/{xasr,funasr,index}.ts`.

use speech_audio::hotwords::{prompt_for, HOTWORD_CPU_PROMPT_TERMS};

use crate::config::{EngineSpec, FamilyOptions, FunAsrNanoPaths, ModelPaths, TransducerPaths};

/// Recognizer families supported by this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// X-ASR streaming Zipformer transducer exported for offline use.
    Xasr,
    /// Fun-ASR-Nano encoder adaptor plus Qwen3-0.6B decoder.
    Funasr,
}

impl Family {
    /// Parse a catalog family id.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "xasr" => Some(Self::Xasr),
            "funasr" => Some(Self::Funasr),
            _ => None,
        }
    }

    /// Catalog family id.
    pub fn id(self) -> &'static str {
        match self {
            Self::Xasr => "xasr",
            Self::Funasr => "funasr",
        }
    }
}

/// One recognizer family.
pub trait FamilyStrategy {
    /// Family implemented by this strategy.
    fn family(&self) -> Family;
    /// Build the recognizer construction options.
    fn engine(&self, paths: &ModelPaths, options: &FamilyOptions) -> EngineSpec;
}

/// X-ASR: greedy search with no hotwords, modified beam search + character modeling unit with them.
pub struct XasrStrategy;

impl FamilyStrategy for XasrStrategy {
    fn family(&self) -> Family {
        Family::Xasr
    }

    fn engine(&self, paths: &ModelPaths, options: &FamilyOptions) -> EngineSpec {
        let root = &paths.root;
        let has_hotwords = !options.hotwords.is_empty();
        EngineSpec {
            tokens: root.join("tokens.txt"),
            num_threads: options.threads,
            provider: "cpu".to_string(),
            debug: 0,
            modeling_unit: if has_hotwords {
                Some("cjkchar".to_string())
            } else {
                None
            },
            decoding_method: Some(
                if has_hotwords {
                    "modified_beam_search"
                } else {
                    "greedy_search"
                }
                .to_string(),
            ),
            max_active_paths: Some(4),
            transducer: Some(TransducerPaths {
                encoder: root.join("encoder-epoch-99-avg-1.int8.onnx"),
                decoder: root.join("decoder-epoch-99-avg-1.onnx"),
                joiner: root.join("joiner-epoch-99-avg-1.int8.onnx"),
            }),
            funasr_nano: None,
        }
    }
}

/// Fun-ASR-Nano: prompt hotwords truncated to the 100-term CPU prompt budget.
pub struct FunasrStrategy;

impl FamilyStrategy for FunasrStrategy {
    fn family(&self) -> Family {
        Family::Funasr
    }

    fn engine(&self, paths: &ModelPaths, options: &FamilyOptions) -> EngineSpec {
        let root = &paths.root;
        let tokenizer = root.join("tokenizer");
        let hotwords = if options.hotwords.is_empty() {
            None
        } else {
            Some(prompt_for(&options.hotwords, HOTWORD_CPU_PROMPT_TERMS))
        };
        EngineSpec {
            tokens: tokenizer.join("merges.txt"),
            num_threads: options.threads,
            provider: "cpu".to_string(),
            debug: 0,
            modeling_unit: None,
            decoding_method: None,
            max_active_paths: None,
            transducer: None,
            funasr_nano: Some(FunAsrNanoPaths {
                encoder_adaptor: root.join("encoder_adaptor.int8.onnx"),
                llm: root.join("llm.int8.onnx"),
                embedding: root.join("embedding.int8.onnx"),
                tokenizer,
                hotwords,
            }),
        }
    }
}

static XASR: XasrStrategy = XasrStrategy;
static FUNASR: FunasrStrategy = FunasrStrategy;

/// Resolve the strategy for a family.
pub fn strategy_for(family: Family) -> &'static dyn FamilyStrategy {
    match family {
        Family::Xasr => &XASR,
        Family::Funasr => &FUNASR,
    }
}

/// Resolve the strategy from a catalog family id.
pub fn strategy_for_id(id: &str) -> Option<&'static dyn FamilyStrategy> {
    Family::from_id(id).map(strategy_for)
}
