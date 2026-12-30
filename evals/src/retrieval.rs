//! Does the search find the right page, in the right version?

use std::{collections::BTreeMap, process::ExitCode, time::Instant};

use clap::{Args, ValueEnum};
use futures::TryStreamExt;
use semver_sage_core::{
    Framework,
    llm::{HttpLlm, LlmProvider},
    prompt::build_messages,
    retriever::DEFAULT_TOP_K,
    scope::{SearchScope, resolve_scope},
    types::{AskRequest, Citation},
};
use serde::Serialize;

use crate::{
    Baseline, Common, Index, bullets,
    judge::judge_faithfulness,
    load_questions,
    metrics::{GoldenItem, Scores, citation_stats, score_item, summarize},
    percent, verdict, write_report,
};

const TOP_K: i64 = 10;

#[derive(Args)]
pub struct Options {
    #[command(flatten)]
    common: Common,
    #[arg(long, value_enum, default_value_t)]
    configs: Configs,
    /// Also generate this many answers with the configured LLM (0: all) and check their citations
    #[arg(long)]
    answers: Option<usize>,
    /// Have the LLM grade the answers' faithfulness to their sources
    #[arg(long)]
    judge: bool,
    /// Only check that every expected page exists in the index
    #[arg(long)]
    check: bool,
}

#[derive(Clone, Copy, PartialEq, Default, ValueEnum)]
enum Configs {
    /// Measure what the version filter brings
    #[default]
    Ablation,
    /// Only the search the API runs
    Production,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Measured {
    name: &'static str,
    summary: Scores,
    by_framework: BTreeMap<Framework, Scores>,
    avg_ms: f64,
    #[serde(skip)]
    results: Vec<Vec<Citation>>,
}

fn scope(item: &GoldenItem, index: &Index) -> SearchScope {
    let request = AskRequest {
        question: item.question.clone(),
        framework: item.request.framework,
        version: item.request.version.clone(),
        compare_version: None,
    };
    resolve_scope(&request, &index.versions)
}

async fn measure(index: &Index, golden: &[GoldenItem], filtered: bool) -> anyhow::Result<Measured> {
    let started = Instant::now();
    let mut results = Vec::with_capacity(golden.len());
    for item in golden {
        results.push(if filtered {
            index.retriever.search(&item.question, &scope(item, index), TOP_K).await?
        } else {
            index.retriever.search_unfiltered(&item.question, TOP_K).await?
        });
    }
    let elapsed = started.elapsed();
    let scores: Vec<Scores> = golden.iter().zip(&results).map(|(item, found)| score_item(item, found)).collect();
    let of = |framework: Framework| {
        summarize(golden.iter().zip(&scores).filter(move |(item, _)| item.framework == framework).map(|(_, s)| s))
    };
    let measured = Measured {
        name: if filtered { "Vector search + version filter (production)" } else { "Vector search, no version filter" },
        summary: summarize(scores.iter()),
        by_framework: index.frameworks.iter().map(|framework| (*framework, of(*framework))).collect(),
        avg_ms: elapsed.as_secs_f64() * 1000.0 / f64::from(u32::try_from(golden.len().max(1))?),
        results,
    };
    let Scores { hit5, reciprocal_rank, .. } = measured.summary;
    println!("{}: hit@5 {}, MRR {reciprocal_rank:.3}", measured.name, percent(hit5));
    Ok(measured)
}

pub async fn run(options: Options) -> anyhow::Result<ExitCode> {
    let index = Index::open(&options.common.frameworks).await?;
    let mut golden: Vec<GoldenItem> = load_questions("evals/golden")?;
    golden.retain(|item| index.frameworks.contains(&item.framework));
    println!("{} questions over {}", golden.len(), index.names());
    if options.check {
        return check(&index, &golden).await;
    }

    let mut measured = vec![];
    if options.configs == Configs::Ablation {
        measured.push(measure(&index, &golden, false).await?);
    }
    let production = measure(&index, &golden, true).await?;
    let answers = match options.answers {
        Some(count) => {
            let count = if count == 0 { golden.len() } else { count.min(golden.len()) };
            evaluate_answers(&index, &golden[..count], options.judge).await?
        }
        None => String::new(),
    };
    let misses = misses(&golden, &production);
    let failures = if options.common.assert { below_baseline(&production, &Baseline::load()?) } else { vec![] };
    measured.push(production);

    let out = &options.common.out;
    write_report(out, "latest.md", &report(&measured, &index, golden.len(), &misses, &answers))?;
    write_report(out, "latest.json", &serde_json::to_string_pretty(&measured)?)?;
    println!("\nReport written to {}", out.join("latest.md").display());
    Ok(if options.common.assert { verdict("Retrieval", &failures) } else { ExitCode::SUCCESS })
}

fn misses(golden: &[GoldenItem], production: &Measured) -> Vec<String> {
    golden
        .iter()
        .zip(&production.results)
        .filter(|(item, found)| score_item(item, found).hit5 == 0.0)
        .map(|(item, found)| {
            let got = found.iter().take(3).map(|c| format!("\n  - got {}@{} {}", c.framework.id(), c.version, c.url));
            format!("- `{}`: \"{}\"{}", item.id, item.question, got.collect::<String>())
        })
        .collect()
}

fn report(measured: &[Measured], index: &Index, count: usize, misses: &[String], answers: &str) -> String {
    let pipelines = measured.iter().map(|Measured { name, summary: s, avg_ms, .. }| {
        format!(
            "| {name} | {} | {} | {} | {:.3} | {} | {avg_ms:.0} ms |\n",
            percent(s.hit1),
            percent(s.hit5),
            percent(s.recall5),
            s.reciprocal_rank,
            percent(s.version_precision5)
        )
    });
    let production = measured.last().map(|m| &m.by_framework);
    let frameworks = production.into_iter().flatten().map(|(framework, s)| {
        format!(
            "| {} | {} | {} | {} | {:.3} | {} |\n",
            framework.label(),
            s.count,
            percent(s.hit1),
            percent(s.hit5),
            s.reciprocal_rank,
            percent(s.version_precision5)
        )
    });
    format!(
        "# Retrieval evals\n\n\
         {count} golden questions ({}). A result is relevant only if it comes from the\n\
         asked framework **and version** and matches an expected docs page or anchor.\n\n\
         | Pipeline | Hit@1 | Hit@5 | Recall@5 | MRR | Version precision@5 | Latency |\n\
         | --- | --- | --- | --- | --- | --- | --- |\n{}\n\
         ## Production pipeline by framework\n\n\
         | Framework | Questions | Hit@1 | Hit@5 | MRR | Version precision@5 |\n\
         | --- | --- | --- | --- | --- | --- |\n{}\n\
         ## Misses (production pipeline, nothing relevant in the top 5)\n\n{}\n{answers}",
        index.names(),
        pipelines.collect::<String>(),
        frameworks.collect::<String>(),
        bullets(misses)
    )
}

async fn evaluate_answers(index: &Index, items: &[GoldenItem], judge: bool) -> anyhow::Result<String> {
    let llm = HttpLlm::new(index.config.llm.clone())?;
    let (mut rows, mut cited, mut dangling, mut grades) = (String::new(), 0u32, 0, vec![]);
    for item in items {
        let scope = scope(item, index);
        let citations = index.retriever.search(&item.question, &scope, DEFAULT_TOP_K).await?;
        let answer: String =
            llm.stream(build_messages(&item.question, &scope.public, &citations)).try_collect().await?;
        let (cites, invalid) = citation_stats(&answer, citations.len());
        cited += u32::from(cites);
        dangling += invalid;
        let grade = if judge { judge_faithfulness(&llm, &citations, &item.question, &answer).await? } else { None };
        grades.extend(grade);
        let (cites, grade) = (if cites { "yes" } else { "no" }, grade.map_or("-".to_owned(), |g| format!("{g:.2}")));
        rows += &format!("| `{}` | {cites} | {invalid} | {grade} |\n", item.id);
        println!("answer {}: cites={cites} invalid={invalid} faithfulness={grade}", item.id);
    }
    let share = f64::from(cited) / f64::from(u32::try_from(items.len().max(1))?);
    let faithfulness = if grades.is_empty() {
        String::new()
    } else {
        let mean = grades.iter().sum::<f64>() / f64::from(u32::try_from(grades.len())?);
        format!(" · mean faithfulness (LLM judge): {mean:.2}")
    };
    Ok(format!(
        "\n## Answers ({})\n\nCited at least one source: {} · dangling [n] markers: {dangling}{faithfulness}\n\n\
         | Question | Cites | Dangling refs | Faithfulness |\n| --- | --- | --- | --- |\n{rows}",
        llm.name(),
        percent(share)
    ))
}

/// Verifies every expected fragment exists in the indexed docs of the item's version.
async fn check(index: &Index, golden: &[GoldenItem]) -> anyhow::Result<ExitCode> {
    let mut problems = vec![];
    for item in golden {
        for fragment in &item.expect {
            let found: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM chunks c
                   JOIN doc_versions v ON v.framework = c.framework AND v.version = $2
                  WHERE c.framework = $1 AND c.first_version_num <= v.version_num AND c.last_version_num >= v.version_num
                    AND (CASE WHEN v.docs_base_url LIKE '%{source}%' THEN c.source_path ELSE c.url_path END
                         || coalesce('#' || c.anchor, '')) LIKE '%' || $3 || '%'
                  LIMIT 1",
            )
            .bind(item.framework.id())
            .bind(&item.version)
            .bind(fragment)
            .fetch_optional(&index.pool)
            .await?;
            if found.is_none() {
                let place = format!("{}@{}", item.framework.id(), item.version);
                problems.push(format!("{}: \"{fragment}\" not found in {place}", item.id));
            }
        }
    }
    if problems.is_empty() {
        println!("All expected pages exist in the index");
        return Ok(ExitCode::SUCCESS);
    }
    println!("{}", problems.join("\n"));
    Ok(ExitCode::FAILURE)
}

/// Where the search dropped below the committed baseline, minus a small tolerance.
fn below_baseline(production: &Measured, baseline: &Baseline) -> Vec<String> {
    let mut failures = vec![];
    for (framework, expected) in &baseline.frameworks {
        let Some(actual) = production.by_framework.get(framework) else { continue };
        for (metric, actual, expected) in
            [("hit5", actual.hit5, expected.hit5), ("reciprocalRank", actual.reciprocal_rank, expected.reciprocal_rank)]
        {
            if actual < expected - baseline.tolerance {
                failures.push(format!("{} {metric}: {actual:.3} < baseline {expected:.3}", framework.id()));
            }
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fails_only_the_frameworks_below_the_baseline_and_its_tolerance() {
        let baseline: Baseline = serde_json::from_str(
            r#"{"tolerance": 0.05, "since": {}, "frameworks": {
                "vue": {"hit5": 1, "reciprocalRank": 0.9}, "react": {"hit5": 1, "reciprocalRank": 0.9},
                "node": {"hit5": 1, "reciprocalRank": 0.9}}}"#,
        )
        .unwrap();
        let scores = |hit5, reciprocal_rank| Scores { count: 1, hit5, reciprocal_rank, ..Scores::default() };
        let production = Measured {
            name: "",
            summary: Scores::default(),
            // Node was not evaluated.
            by_framework: [(Framework::Vue, scores(0.96, 0.86)), (Framework::React, scores(0.9, 0.86))].into(),
            avg_ms: 0.0,
            results: vec![],
        };
        assert_eq!(below_baseline(&production, &baseline), ["react hit5: 0.900 < baseline 1.000"]);
    }
}
