use crate::config::apps::AppConfig;
use crate::patcher::plan::PatchPlan;
use std::path::Path;

pub struct MorpheCliArgs {
    pub cli_jar: String,
    pub patches_arg: String,
    pub output_apk: String,
    pub input_apk: String,
    pub included: Vec<String>,
    pub excluded: Vec<String>,
    pub raw_args: Vec<String>,
    pub keystore: Option<(String, String, String)>,
}

#[cfg(test)]
pub fn build_args(
    tools_dir: &str,
    repo_or_alias: &str,
    app: &AppConfig,
    input_apk: &str,
    output_apk: &str,
    plan: &PatchPlan,
) -> MorpheCliArgs {
    build_args_with_branch(
        tools_dir,
        repo_or_alias,
        None,
        app,
        input_apk,
        output_apk,
        plan,
    )
}

pub fn build_args_with_branch(
    tools_dir: &str,
    repo_or_alias: &str,
    source_branch: Option<&str>,
    app: &AppConfig,
    input_apk: &str,
    output_apk: &str,
    plan: &PatchPlan,
) -> MorpheCliArgs {
    let cli_jar = format!("{tools_dir}/morphe-cli.jar");
    let effective_branch = app
        .patches_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            app.patch_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| source_branch.map(str::trim).filter(|s| !s.is_empty()));
    let expected_mpp =
        crate::utils::tools::mpp_bundle_path(tools_dir, repo_or_alias, effective_branch);

    let patches_arg = if Path::new(&expected_mpp).exists() {
        expected_mpp
    } else if repo_or_alias.contains('/') {
        format!("https://github.com/{repo_or_alias}")
    } else {
        "https://github.com/MorpheApp/morphe-patches".to_string()
    };

    let mut raw_args = Vec::new();
    if let Some(args) = &app.patcher_args {
        for part in args.split_whitespace() {
            raw_args.push(part.trim_matches('\'').to_string());
        }
    }

    let keystore = app.keystore.as_ref().and_then(|ks| {
        if Path::new(&ks.file).exists() {
            let pass = crate::utils::get_keystore_password();
            Some((ks.file.clone(), ks.alias.clone(), pass))
        } else {
            None
        }
    });

    MorpheCliArgs {
        cli_jar,
        patches_arg,
        output_apk: output_apk.to_string(),
        input_apk: input_apk.to_string(),
        included: plan.included.clone(),
        excluded: plan.excluded.clone(),
        raw_args,
        keystore,
    }
}
