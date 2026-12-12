//! `cue login` (Go's `newLoginCmd`): logs into a CUE registry with the OAuth 2.0 device flow,
//! or stores a token given with `--token`.

use std::io::Write as _;

use cuecue_registry::{Env, OAuth, Resolver, Token};

use crate::{Fail, Result};

#[derive(clap::Args, Debug)]
pub(crate) struct LoginArgs {
    registry: Option<String>,
    /// provide an access token rather than starting the OAuth device flow
    #[arg(long)]
    token: Option<String>,
}

pub(crate) fn login(a: &LoginArgs) -> Result<()> {
    let fail = |e: &dyn std::fmt::Display| Fail::new(e.to_string());
    let spec = match &a.registry {
        Some(r) => r.clone(),
        None => std::env::var("CUE_REGISTRY").unwrap_or_default(),
    };
    let hosts = Resolver::from_cue_registry(&spec)
        .map_err(|e| fail(&e))?
        .all_hosts();
    let (host, insecure) = match hosts.as_slice() {
        [] => return Err(Fail::new("no CUE registry to log into")),
        [h] => h.clone(),
        _ => return Err(Fail::new("need a single CUE registry to log into")),
    };
    let env = Env::process();
    let logins = env.config_dir().map_err(|e| {
        Fail::new(format!(
            "cannot find the path to store CUE registry logins: {e}"
        ))
    })?;
    let logins = logins.join("logins.json");
    let tok = match a.token.as_deref() {
        Some("") => return Err(Fail::new("the --token flag needs a non-empty string")),
        None => device_flow(&OAuth::new(env, &host, insecure))?,
        Some(t) if token_format(t) => Token {
            access_token: t.to_owned(),
            ..Token::default()
        },
        Some(_) => {
            return Err(Fail::new(
                "unknown token format, expected a prefix like appv1_",
            ));
        }
    };
    cuecue_registry::store_login(&logins, &host, tok)
        .map_err(|e| Fail::new(format!("cannot store CUE registry logins: {e}")))?;
    let _ = writeln!(
        std::io::stdout(),
        "Login for {host} stored in {}",
        logins.display()
    );
    Ok(())
}

fn device_flow(oauth: &OAuth) -> Result<Token> {
    // Go's message ends in a newline and is printed with another; ours is printed as is.
    let da = oauth.device_auth().map_err(|e| match e.status {
        Some(code @ (404 | 405)) => Fail::new(format!(
            "cannot start the OAuth2 device flow: {code} {}\n\nTo log into a standard OCI registry, use 'docker login' or 'podman login' instead:\n\n\thttps://cuelang.org/docs/reference/modules/#authorization\n\n",
            cuecue_registry::status_text(code)
        )),
        _ => Fail::new(format!(
            "cannot start the OAuth2 device flow: {}",
            e.message
        )),
    })?;
    let mut out = std::io::stdout();
    let _ = writeln!(
        out,
        "Enter the code {} via: {}\nOr just open: {}\n",
        da.user_code, da.verification_uri, da.verification_uri_complete
    );
    let _ = out.flush();
    oauth
        .device_access_token(&da)
        .map_err(|e| Fail::new(format!("cannot obtain the OAuth2 token: {e}")))
}

/// Go's `tokenRegex`: `^\w{2,10}v\d{1,3}_.+$`.
fn token_format(t: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?-u:\w){2,10}v(?-u:\d){1,3}_.+$").unwrap_or_else(|_| unreachable!())
    });
    RE.is_match(t)
}
