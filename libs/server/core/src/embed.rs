use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, anyhow};
use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::Tensor,
};
use tokenizers::{EncodeOptions, Tokenizer};
use tokio::{io::AsyncWriteExt, sync::OnceCell};

pub const EMBEDDING_DIM: usize = 384;

/// bge models expect this instruction in front of queries (not documents).
const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
const MAX_TOKENS: usize = 512;
/// The quantized weights the index was built with: another file gives slightly different vectors.
const MODEL_FILE: &str = "onnx/model_quantized.onnx";
const TOKENIZER_FILE: &str = "tokenizer.json";

/// Local sentence embeddings (bge-small, 384 dimensions), loaded on first use.
pub struct Embedder {
    model: String,
    cache_dir: PathBuf,
    loaded: OnceCell<Arc<Loaded>>,
}

struct Loaded {
    tokenizer: Tokenizer,
    session: Mutex<Session>,
}

impl Embedder {
    pub fn new(model: &str, cache_dir: &Path) -> Self {
        Self { model: model.to_owned(), cache_dir: cache_dir.to_owned(), loaded: OnceCell::new() }
    }

    /// Loads the model ahead of the first question.
    pub async fn warm_up(&self) -> anyhow::Result<()> {
        self.load().await.map(|_| ())
    }

    pub async fn embed_query(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        let mut embeddings = self.embed_documents(vec![format!("{BGE_QUERY_PREFIX}{text}")]).await?;
        embeddings.pop().context("the model returned no embedding")
    }

    pub async fn embed_documents(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let loaded = self.load().await?.clone();
        tokio::task::spawn_blocking(move || loaded.embed(texts)).await?
    }

    async fn load(&self) -> anyhow::Result<&Arc<Loaded>> {
        self.loaded
            .get_or_try_init(|| async {
                let tokenizer = self.model_file(TOKENIZER_FILE).await?;
                let weights = self.model_file(MODEL_FILE).await?;
                tokio::task::spawn_blocking(move || Loaded::open(&tokenizer, &weights)).await?.map(Arc::new)
            })
            .await
    }

    /// A file of the model, downloaded from Hugging Face once (same cache layout as transformers.js).
    async fn model_file(&self, name: &str) -> anyhow::Result<PathBuf> {
        let path = self.cache_dir.join(&self.model).join(name);
        if tokio::fs::try_exists(&path).await? {
            return Ok(path);
        }
        let url = format!("https://huggingface.co/{}/resolve/main/{name}", self.model);
        tracing::info!("Downloading {url}");
        let mut response = reqwest::get(&url).await?.error_for_status()?;
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await.with_context(|| format!("can't create {}", dir.display()))?;
        }
        // Renamed once complete: a download cut short never passes for the model.
        let partial = path.with_extension(format!("{}.part", std::process::id()));
        let mut file = tokio::fs::File::create(&partial).await?;
        while let Some(bytes) = response.chunk().await? {
            file.write_all(&bytes).await?;
        }
        file.sync_all().await?;
        tokio::fs::rename(&partial, &path).await?;
        Ok(path)
    }
}

/// ONNX Runtime errors carry the session builder, which can't cross threads.
fn ort_error(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("ONNX Runtime: {error}")
}

impl Loaded {
    fn open(tokenizer: &Path, weights: &Path) -> anyhow::Result<Self> {
        let tokenizer = tokenizers::from_file(tokenizer).map_err(|err| anyhow!("tokenizer: {err}"))?;
        let environment = ort::init().with_telemetry(false).build().map_err(ort_error)?;
        let session = Session::builder(&environment)
            .map_err(ort_error)?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(ort_error)?
            // Without it, buffers of the longest text ever embedded stay allocated.
            .with_memory_pattern(false)
            .map_err(ort_error)?
            .commit_from_file(weights)
            .map_err(ort_error)?;
        Ok(Self { tokenizer, session: Mutex::new(session) })
    }

    fn embed(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        let options = EncodeOptions::default().without_truncation().without_padding();
        let encodings = self.tokenizer.encode(texts, &options).wait().map_err(|err| anyhow!("tokenizer: {err}"))?;
        // Long texts are cut after the closing [SEP] token was added, so they lose it. The library's
        // own truncation keeps it, but the index was built this way (transformers.js) and vectors
        // must stay comparable.
        let tokens: Vec<&[u32]> = encodings.iter().map(|e| &e.ids()[..e.ids().len().min(MAX_TOKENS)]).collect();
        let (ids, mask, length) = pad(&tokens);
        let shape = [tokens.len(), length];
        let size = ids.len();
        let tensor = |values: Vec<i64>| Tensor::from_array((shape, values)).map_err(ort_error);
        let inputs = ort::inputs![
            "input_ids" => tensor(ids)?,
            "attention_mask" => tensor(mask)?,
            // One sentence per text: every token is of type 0.
            "token_type_ids" => tensor(vec![0; size])?,
        ];
        let mut session = self.session.lock().map_err(|_| anyhow!("a previous embedding crashed"))?;
        let outputs = session.run(inputs).map_err(ort_error)?;
        let (dims, values) = outputs["last_hidden_state"].try_extract_tensor::<f32>().map_err(ort_error)?;
        anyhow::ensure!(dims.last() == Some(&(EMBEDDING_DIM as i64)), "unexpected embedding size {dims:?}");
        // CLS pooling: the first token's vector stands for the whole text.
        let stride = shape[1] * EMBEDDING_DIM;
        Ok(values.chunks(stride).map(|text| normalize(&text[..EMBEDDING_DIM])).collect())
    }
}

/// Lays texts out as a rectangle as wide as the longest one: (token ids, attention mask, width).
/// [PAD] is token 0 in BERT vocabularies.
fn pad(tokens: &[&[u32]]) -> (Vec<i64>, Vec<i64>, usize) {
    let width = tokens.iter().map(|t| t.len()).max().unwrap_or(0);
    let cells = |cell: fn(Option<&u32>) -> i64| {
        tokens.iter().flat_map(|text| (0..width).map(move |i| cell(text.get(i)))).collect()
    };
    (cells(|id| id.map_or(0, |id| i64::from(*id))), cells(|id| i64::from(id.is_some())), width)
}

fn normalize(vector: &[f32]) -> Vec<f32> {
    let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
    vector.iter().map(|v| v / norm).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_are_padded_to_their_longest_text() {
        assert_eq!(pad(&[&[7, 8, 9], &[5]]), (vec![7, 8, 9, 5, 0, 0], vec![1, 1, 1, 1, 0, 0], 3));
    }

    #[test]
    fn vectors_have_unit_length() {
        assert_eq!(normalize(&[3.0, 4.0]), [0.6, 0.8]);
        assert_eq!(normalize(&[0.0, 0.0]), [0.0, 0.0]);
    }
}
