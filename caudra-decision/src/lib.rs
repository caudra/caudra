#![forbid(unsafe_code)]

pub mod client;
pub mod engine;
mod gemini;
mod openai;
pub mod question_set;
pub mod wire;

pub use client::HttpDecisionClient;
pub use engine::{
    Billed, CachedDecisionEngine, Capabilities, Deadlines, DecisionEngine, DecisionError, Meter,
    ReplyLatency, Unmetered,
};
pub use question_set::QuestionSet;
pub use wire::{
    Answer, ChoiceAnswer, DecisionImage, DecisionRequest, DecisionResponse, ImageDetail, ImageType,
    NoulAnswer, Question, QuestionType, Questions, ScoreAnswer, Usage,
};
