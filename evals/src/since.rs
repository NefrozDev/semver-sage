//! Does the history search name the oldest indexed version whose docs cover the subject? Expected
//! versions are what the indexed docs show (a backport documented in an older major counts), not
//! release notes.

use std::process::ExitCode;

use semver_sage_core::{
    Framework,
    detect::{is_since_when_question, since_topics},
    scope::resolve_scope,
    types::AskRequest,
};

use crate::{
    Baseline, Common, Index, bullets, load_questions,
    metrics::{Set, SinceItem, SinceScore, SinceSummary, score_since, summarize_since},
    percent, verdict, write_report,
};

struct Row {
    item: SinceItem,
    score: SinceScore,
    earliest: Option<String>,
}

fn summary(rows: &[Row], keep: impl Fn(&SinceItem) -> bool + Clone) -> SinceSummary {
    summarize_since(rows.iter().filter(move |row| keep(&row.item)).map(|row| row.score))
}

pub async fn run(options: Common) -> anyhow::Result<ExitCode> {
    let index = Index::open(&options.frameworks).await?;
    let mut items: Vec<SinceItem> = load_questions("evals/golden-since")?;
    items.retain(|item| index.frameworks.contains(&item.framework));
    println!("{} \"since when?\" questions over {}", items.len(), index.names());

    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let request = AskRequest { framework: Some(item.framework), ..AskRequest::question(&item.question) };
        let scope = resolve_scope(&request, &index.versions);
        let found = index.retriever.search_history(&item.question, &since_topics(&item.question), &scope).await?;
        let cited: Vec<&str> = found.iter().flat_map(|f| &f.citations).map(|c| c.version.as_str()).collect();
        let earliest = found.as_ref().and_then(|f| f.range.earliest.clone());
        let score = score_since(&item, is_since_when_question(&item.question), earliest.as_deref(), &cited);
        let (mark, got) = (if score.correct { "ok  " } else { "MISS" }, earliest.as_deref().unwrap_or("nothing"));
        println!("{mark} {}: {got} (expected {})", item.id, item.earliest);
        rows.push(Row { item, score, earliest });
    }

    write_report(&options.out, "since.md", &report(&rows, &index.frameworks))?;
    println!(
        "\nAccuracy {} (holdout {}). Report: {}",
        percent(summary(&rows, |_| true).accuracy),
        percent(summary(&rows, |item| item.set == Set::Holdout).accuracy),
        options.out.join("since.md").display()
    );
    if !options.assert {
        return Ok(ExitCode::SUCCESS);
    }
    let baseline = Baseline::load()?;
    let failures: Vec<String> = baseline
        .since
        .iter()
        .filter(|(framework, _)| index.frameworks.contains(framework))
        .map(|(framework, expected)| (framework, expected, summary(&rows, |i| i.framework == *framework).accuracy))
        .filter(|(_, expected, actual)| *actual < **expected - baseline.tolerance)
        .map(|(framework, expected, actual)| format!("{}: {actual:.3} < baseline {expected:.3}", framework.id()))
        .collect();
    Ok(verdict("\"Since when?\" accuracy", &failures))
}

fn report(rows: &[Row], frameworks: &[Framework]) -> String {
    let line = |name: &str, s: SinceSummary| {
        let (accuracy, cited, detection) = (percent(s.accuracy), percent(s.cited), percent(s.detection));
        format!("| {name} | {} | {accuracy} | {cited} | {detection} |\n", s.count)
    };
    let mut table = line("All", summary(rows, |_| true));
    table += &line("Tuning", summary(rows, |item| item.set == Set::Tuning));
    table += &line("Holdout", summary(rows, |item| item.set == Set::Holdout));
    for framework in frameworks {
        table += &line(framework.label(), summary(rows, |item| item.framework == *framework));
    }
    let misses: Vec<String> = rows
        .iter()
        .filter(|row| !row.score.correct || !row.score.detected)
        .map(|Row { item, score, earliest }| {
            let got = earliest.as_deref().unwrap_or("nothing");
            let undetected = if score.detected { "" } else { ", not detected as a \"since when?\" question" };
            format!("- `{}`: \"{}\" -> {got} (expected {}){undetected}", item.id, item.question, item.earliest)
        })
        .collect();
    format!(
        "# \"Since when?\" evals\n\n\
         Does the history search name the oldest indexed version whose docs cover the subject? Expected\n\
         versions are what the indexed docs show, so a feature backported to an older major counts there.\n\
         \"Tuning\" questions calibrated the search; \"holdout\" questions were only run afterwards.\n\n\
         | Set | Questions | Earliest version right | Expected version cited | Detected |\n\
         | --- | --- | --- | --- | --- |\n{table}\n## Misses\n\n{}\n",
        bullets(&misses)
    )
}
