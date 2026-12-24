use tempfile::TempDir;
use trace::scan::scan_repo;
use trace::tree_sitter_detector::Lang;

#[test]
fn terraform_fixture_indexes_resources_and_references() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("main.tf"),
        r#"
variable "env" {
  type = string
}

module "vpc" {
  source = "./modules/vpc"
  env    = var.env
}

resource "aws_s3_bucket" "logs" {
  bucket = var.env
}

output "logs_arn" {
  value = aws_s3_bucket.logs.arn
}
"#,
    )
    .unwrap();

    let (graph, stats) = scan_repo(dir.path());
    assert_eq!(stats.files_total, 1);
    assert_eq!(stats.errors, 0);
    assert_eq!(
        graph.file("main.tf").unwrap().facts.language,
        Some(Lang::Terraform)
    );

    let sym_names: Vec<&str> = graph.symbols().map(|s| s.name.as_str()).collect();
    assert!(sym_names.contains(&"var.env"), "symbols: {sym_names:?}");
    assert!(sym_names.contains(&"module.vpc"), "symbols: {sym_names:?}");
    assert!(
        sym_names.contains(&"aws_s3_bucket.logs"),
        "symbols: {sym_names:?}"
    );
    assert!(
        sym_names.contains(&"output.logs_arn"),
        "symbols: {sym_names:?}"
    );

    let imports: Vec<&str> = graph.imports().map(|i| i.to_module.as_str()).collect();
    assert!(imports.contains(&"./modules/vpc"), "imports: {imports:?}");

    let refs: Vec<(Option<&str>, &str)> = graph
        .call_edges()
        .map(|e| (e.qualifier.as_deref(), e.callee.as_str()))
        .collect();
    assert!(
        refs.contains(&(Some("var"), "env")),
        "missing var.env reference in {refs:?}"
    );
    assert!(
        refs.contains(&(Some("aws_s3_bucket.logs"), "arn")),
        "missing aws_s3_bucket.logs.arn reference in {refs:?}"
    );
}
