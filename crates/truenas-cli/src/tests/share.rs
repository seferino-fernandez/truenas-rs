use super::{
    Fake, Leaf, Value, assert_confirmation, assert_one_write, json, request_pairs, run_tls_command,
};
use anyhow::{Context as _, ensure};

type Setup = fn(&Fake, &str) -> std::io::Result<()>;

pub(super) async fn check_destructive(
    noun: &str,
    prefix: &str,
    setup: Setup,
    cases: [(&str, Vec<&str>, Value); 2],
    updated: Value,
) -> anyhow::Result<()> {
    for (verb, extra, wire) in cases {
        let method = format!("{prefix}.{verb}");
        let fake = Fake::default();
        setup(&fake, "25.10.8")?;
        let listener = fake.listen(Leaf::Loopback).await?;
        let run = async |args: &[&str], config: &str| {
            run_tls_command(&listener, noun, args, config, |_| {}).await
        };
        let mut args = vec![verb, "1", "-o", "json"];
        args.extend(extra);
        assert_confirmation(&run(&args, "").await?, &method)?;
        args.push("--dry-run");
        let preview: Value = serde_json::from_slice(&run(&args, "").await?.stdout)?;
        ensure!(
            preview.get("params") == Some(&wire) && preview.get("method") == Some(&json!(method)),
            "wrong preview: {preview}"
        );
        ensure!(
            preview
                .get("at_stake")
                .and_then(Value::as_array)
                .is_some_and(|effects| effects.len() >= 2),
            "missing effects: {preview}"
        );
        listener.task.await??;
        check_preflight(&fake, prefix)?;
        args.pop();
        args.push("--yes");
        let sender = Fake::default();
        setup(&sender, "25.10.8")?;
        let send_listener = sender.listen(Leaf::Loopback).await?;
        let out = run_tls_command(&send_listener, noun, &args, "", |_| {}).await?;
        let result: Value = serde_json::from_slice(&out.stdout)?;
        if verb == "delete" {
            ensure!(
                result == json!({"id":1,"deleted":true}),
                "wrong deletion result: {result}"
            );
        } else {
            ensure!(result == updated, "wrong updated record: {result}");
            let field = if noun == "nfs-share" { "path" } else { "name" };
            let identity = updated
                .get(field)
                .and_then(Value::as_str)
                .context("missing expected identity")?;
            let note = String::from_utf8(out.stderr)?;
            ensure!(
                note == format!("updated {identity}\n"),
                "wrong change note: {note:?}"
            );
        }
        send_listener.task.await??;
        let log = sender.received();
        let reads = assert_one_write(&log, &method, &wire);
        ensure!(reads.is_empty(), "unexpected reads: {reads:?}");
    }
    Ok(())
}

fn select(prefix: &str) -> anyhow::Result<&'static [&'static str]> {
    match prefix {
        "sharing.nfs" => Ok(truenas_core::NfsShare::SELECT),
        "sharing.smb" => Ok(truenas_core::SmbShare::SELECT),
        _ => anyhow::bail!("unknown share prefix {prefix}"),
    }
}

fn check_preflight(fake: &Fake, prefix: &str) -> anyhow::Result<()> {
    let calls = request_pairs(fake)?;
    let [login, read] = calls.as_slice() else {
        anyhow::bail!("expected login and one preflight: {calls:?}");
    };
    ensure!(login.0 == "auth.login_ex", "unexpected login: {login:?}");
    ensure!(
        read == &(
            json!(format!("{prefix}.query")),
            json!([[["id","=",1]],{"limit":1,"select":select(prefix)?}])
        ),
        "unexpected preflight: {read:?}"
    );
    Ok(())
}

pub(super) async fn check_decline(
    noun: &str,
    prefix: &str,
    setup: Setup,
    target: &str,
    (flag, update_params, update_effect): (&str, &str, &str),
) -> anyhow::Result<()> {
    for (verb, extra, params, effect) in [
        (
            "delete",
            vec![],
            "[1]",
            "Deleting this share removes client access through it. The data under its path is preserved.",
        ),
        ("update", vec![flag, "true"], update_params, update_effect),
    ] {
        let fake = Fake::default();
        setup(&fake, "25.10.8")?;
        let listener = fake.listen(Leaf::Loopback).await?;
        let mut args = vec![verb, "1"];
        args.extend(extra);
        super::call::decline_preview(
            &listener,
            noun,
            &args,
            &[
                &format!("{prefix}.{verb} (destructive)"),
                params,
                "At stake:",
                target,
                effect,
                "Send this call? [y/N]",
            ],
        )
        .await?;
        listener.task.await??;
        check_preflight(&fake, prefix)?;
    }
    Ok(())
}
