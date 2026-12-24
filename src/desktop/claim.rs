//! Who may act on the desktop: one named agent at a time, until it lets go or is idle too long.

use super::*;

const TTL: u64 = 300; // idle seconds before an unreleased claim lapses

pub(super) struct Claim {
    pub(super) name: String,
    pub(super) token: String,
    ttl: u64,
    last: f64,
}

impl Claim {
    fn left(&self) -> f64 {
        self.ttl as f64 - (monotonic() - self.last)
    }
}

impl Desktop {
    /// The claim as clients see it, dropped here once it has lapsed.
    pub(super) fn claim_info(&mut self) -> Value {
        self.claim.take_if(|c| c.left() < 0.0);
        self.claim.as_ref().map_or(Value::Null, |c| json!({"name": c.name, "expires_in": c.left().round() as i64}))
    }

    pub(super) fn claim(&mut self, args: &[String], token: Option<&str>) -> Result<Value> {
        let (name, ttl) = match args {
            [name] => (name, TTL),
            [name, ttl] => (name, ttl.parse().ok().filter(|t| (10..=3600).contains(t)).ok_or_else(|| anyhow!("claim idle time must be 10..3600 s"))?),
            _ => bail!("claim requires NAME [IDLE_SECONDS]"),
        };
        let shown = name.chars().count() <= 40 && !name.trim().is_empty() && !name.chars().any(char::is_control);
        if !shown || name.starts_with('-') {
            bail!("claim NAME is 1..40 characters and doesn't start with -");
        }
        let held = self.claim_info();
        if let Some(c) = self.claim.as_ref().filter(|c| token != Some(&c.token)) {
            bail!("claimed by {} (lapses in {} s idle)", c.name, held["expires_in"]);
        }
        let token = match self.claim.take() {
            Some(c) => c.token,
            None => new_token()?,
        };
        self.claim = Some(Claim { name: name.clone(), token: token.clone(), ttl, last: monotonic() });
        Ok(json!({"ok": true, "token": token}))
    }

    pub(super) fn unclaim(&mut self, token: Option<&str>) -> Result<Value> {
        self.claim_info();
        if let Some(c) = self.claim.as_ref().filter(|c| token != Some(&c.token)) {
            bail!("claimed by {}; only its holder can release it", c.name);
        }
        self.claim = None;
        Ok(json!({"ok": true}))
    }

    /// The gate for commands that act: refuses while someone else holds the desktop, and
    /// counts as activity for the one that does.
    pub(super) fn must_hold_claim(&mut self, token: Option<&str>) -> Result<()> {
        let held = self.claim_info();
        let Some(c) = self.claim.as_mut() else { return Ok(()) };
        if token != Some(&c.token) {
            bail!("agent desktop is claimed by {}; set AGENT_DESK_CLAIM or wait ({} s idle left)", c.name, held["expires_in"]);
        }
        c.last = monotonic();
        Ok(())
    }
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 12];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex(&bytes))
}
