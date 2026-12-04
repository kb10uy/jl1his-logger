use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, sqlite::SqliteRow};
use time::{Duration, OffsetDateTime};
use url::{Host, Url};

use crate::{
    db::Db,
    store::{
        Fault, MAX_TEXT_BYTES, OAUTH_TOKEN_PREFIX, StoreError, WriteTx,
        access::{self, Principal, UserAccess},
        hash_token, name as store_name, new_id, now, random_token, timestamp,
    },
};

pub const CODE_PREFIX: &str = "HISLoac_";
pub const CODE_TTL: Duration = Duration::minutes(10);
pub const IDLE_TTL: Duration = Duration::days(1);
pub const MAX_IDLE_CLIENTS: i64 = 1000;
pub const MAX_REDIRECT_URIS: usize = 10;
const TOUCH_INTERVAL: Duration = Duration::days(1);
const UNNAMED: &str = "Unnamed client";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInput {
    pub name: Option<String>,
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub created_at: String,
}

impl Client {
    fn from_row(row: &SqliteRow) -> Result<Client, StoreError> {
        let redirect_uris: String = row.try_get("redirect_uris")?;
        Ok(Client {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            redirect_uris: serde_json::from_str(&redirect_uris)
                .map_err(|e| StoreError::Invalid(format!("redirect URIs are not a list: {e}").into()))?,
            created_at: row.try_get("created_at")?,
        })
    }

    pub fn allows(&self, redirect_uri: &str) -> bool {
        let Ok(asked) = Url::parse(redirect_uri) else {
            return false;
        };
        self.redirect_uris.iter().any(|registered| {
            registered == redirect_uri
                || Url::parse(registered).is_ok_and(|mut registered| {
                    let mut asked = asked.clone();
                    is_loopback(&registered)
                        && registered.set_port(None).is_ok()
                        && asked.set_port(None).is_ok()
                        && registered == asked
                })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub id: String,
    pub user_id: String,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub logbook_ids: Vec<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

impl Grant {
    fn from_row(row: &SqliteRow) -> Result<Grant, StoreError> {
        let scopes: String = row.try_get("scopes")?;
        Ok(Grant {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            client_id: row.try_get("client_id")?,
            client_name: row.try_get("client_name")?,
            redirect_uri: row.try_get("redirect_uri")?,
            logbook_ids: serde_json::from_str(&scopes)
                .map_err(|e| StoreError::Invalid(format!("grant scopes are not a list: {e}").into()))?,
            created_at: row.try_get("created_at")?,
            last_used_at: row.try_get("last_used_at")?,
        })
    }
}

const SELECT: &str = "SELECT g.id, g.user_id, g.client_id, c.name AS client_name, g.redirect_uri, g.created_at, \
     g.last_used_at, \
     (SELECT json_group_array(logbook_id) FROM \
      (SELECT logbook_id FROM oauth_grant_scopes WHERE grant_id = g.id ORDER BY logbook_id)) AS scopes \
     FROM oauth_grants g JOIN oauth_clients c ON c.id = g.client_id";

fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http"
        && match url.host() {
            Some(Host::Domain(domain)) => domain == "localhost",
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        }
}

fn redirect_uri(uri: &str) -> Result<(), StoreError> {
    let refused = |reason: &str| {
        StoreError::Invalid(
            Fault::coded("oauth_redirect_uri", format!("the redirect URI {uri:?} {reason}")).with("uri", uri),
        )
    };
    if uri.len() > MAX_TEXT_BYTES {
        return Err(refused("is too long"));
    }
    let url = Url::parse(uri).map_err(|_| refused("is not a URL"))?;
    if url.fragment().is_some() {
        return Err(refused("has a fragment"));
    }
    if url.scheme() != "https" && !is_loopback(&url) {
        return Err(refused("is neither https nor http on the loopback address"));
    }
    Ok(())
}

async fn sweep(tx: &mut WriteTx) -> Result<(), StoreError> {
    let now = OffsetDateTime::now_utc();
    sqlx::query("DELETE FROM oauth_codes WHERE expires_at <= ?")
        .bind(timestamp(now))
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM oauth_grants WHERE token_hash IS NULL \
         AND NOT EXISTS (SELECT 1 FROM oauth_codes WHERE grant_id = oauth_grants.id)",
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM oauth_clients WHERE idle_since <= ? \
         AND NOT EXISTS (SELECT 1 FROM oauth_grants WHERE client_id = oauth_clients.id)",
    )
    .bind(timestamp(now - IDLE_TTL))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn register(tx: &mut WriteTx, input: &ClientInput) -> Result<Client, StoreError> {
    let name = match input.name.as_deref().map(str::trim) {
        None | Some("") => UNNAMED,
        Some(name) => store_name("an OAuth client", name)?,
    };
    if input.redirect_uris.is_empty() || input.redirect_uris.len() > MAX_REDIRECT_URIS {
        return Err(StoreError::Invalid(Fault::coded(
            "oauth_redirect_uri",
            format!("a client needs 1 to {MAX_REDIRECT_URIS} redirect URIs"),
        )));
    }
    for uri in &input.redirect_uris {
        redirect_uri(uri)?;
    }
    sweep(tx).await?;
    let idle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM oauth_clients c WHERE NOT EXISTS (SELECT 1 FROM oauth_grants WHERE client_id = c.id)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if idle >= MAX_IDLE_CLIENTS {
        return Err(StoreError::Conflict(Fault::coded(
            "oauth_clients_full",
            "too many clients are registered and not yet authorized; try again later",
        )));
    }
    let id = new_id();
    let now = now();
    sqlx::query("INSERT INTO oauth_clients (id, name, redirect_uris, created_at, idle_since) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(name)
        .bind(serde_json::to_string(&input.redirect_uris).expect("strings serialize"))
        .bind(&now)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
    client(tx, &id).await?.ok_or(StoreError::NotFound("OAuth client"))
}

pub async fn client(conn: &mut SqliteConnection, id: &str) -> Result<Option<Client>, StoreError> {
    sqlx::query("SELECT id, name, redirect_uris, created_at FROM oauth_clients WHERE id = ?")
        .bind(id)
        .fetch_optional(conn)
        .await?
        .map(|row| Client::from_row(&row))
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub logbook_ids: Vec<String>,
}

pub async fn approve(tx: &mut WriteTx, user: &UserAccess, approval: &Approval) -> Result<String, StoreError> {
    let user = user.revalidate(tx).await?;
    let client = client(tx, &approval.client_id)
        .await?
        .ok_or(StoreError::NotFound("OAuth client"))?;
    if !client.allows(&approval.redirect_uri) {
        return Err(StoreError::Invalid(
            Fault::coded("oauth_redirect_uri", "the redirect URI is not one of the client's")
                .with("uri", approval.redirect_uri.as_str()),
        ));
    }
    if !is_challenge(&approval.code_challenge) {
        return Err(StoreError::Invalid(
            "the code challenge is not an S256 challenge".into(),
        ));
    }
    let scopes: BTreeSet<&str> = approval.logbook_ids.iter().map(String::as_str).collect();
    if scopes.is_empty() {
        return Err(StoreError::Invalid(Fault::coded(
            "oauth_needs_logbook",
            "a grant needs a Logbook",
        )));
    }
    let principal = Principal::user(user.user_id());
    for logbook_id in &scopes {
        access::logbook(tx, &principal, logbook_id).await?;
    }

    sweep(tx).await?;
    sqlx::query("DELETE FROM oauth_grants WHERE client_id = ? AND user_id = ?")
        .bind(&client.id)
        .bind(user.user_id())
        .execute(&mut **tx)
        .await?;
    let id = new_id();
    let now = OffsetDateTime::now_utc();
    sqlx::query("INSERT INTO oauth_grants (id, client_id, user_id, redirect_uri, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(&client.id)
        .bind(user.user_id())
        .bind(&approval.redirect_uri)
        .bind(timestamp(now))
        .execute(&mut **tx)
        .await?;
    for logbook_id in &scopes {
        sqlx::query("INSERT INTO oauth_grant_scopes (grant_id, logbook_id) VALUES (?, ?)")
            .bind(&id)
            .bind(logbook_id)
            .execute(&mut **tx)
            .await?;
    }
    let code = format!("{CODE_PREFIX}{}", random_token());
    sqlx::query("INSERT INTO oauth_codes (code_hash, grant_id, code_challenge, expires_at) VALUES (?, ?, ?, ?)")
        .bind(hash_token(&code))
        .bind(&id)
        .bind(&approval.code_challenge)
        .bind(timestamp(now + CODE_TTL))
        .execute(&mut **tx)
        .await?;
    Ok(code)
}

fn is_challenge(challenge: &str) -> bool {
    URL_SAFE_NO_PAD.decode(challenge).is_ok_and(|hash| hash.len() == 32)
}

fn verifies(verifier: &str, challenge: &str) -> bool {
    let unreserved = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    (43..=128).contains(&verifier.len())
        && verifier.bytes().all(unreserved)
        && URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub client_id: String,
    pub code: String,
    pub redirect_uri: String,
    pub code_verifier: String,
}

pub async fn exchange(tx: &mut WriteTx, exchange: &Exchange) -> Result<Option<String>, StoreError> {
    let code_hash = hash_token(&exchange.code);
    let row = sqlx::query(
        "SELECT c.grant_id, c.code_challenge, c.expires_at, g.client_id, g.redirect_uri \
         FROM oauth_codes c JOIN oauth_grants g ON g.id = c.grant_id JOIN users u ON u.id = g.user_id \
         WHERE c.code_hash = ? AND u.disabled_at IS NULL",
    )
    .bind(&code_hash)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    sqlx::query("DELETE FROM oauth_codes WHERE code_hash = ?")
        .bind(&code_hash)
        .execute(&mut **tx)
        .await?;
    let grant_id: String = row.try_get("grant_id")?;
    let (challenge, expires_at): (String, String) = (row.try_get("code_challenge")?, row.try_get("expires_at")?);
    let (client_id, redirect_uri): (String, String) = (row.try_get("client_id")?, row.try_get("redirect_uri")?);
    let matches = expires_at > now()
        && client_id == exchange.client_id
        && redirect_uri == exchange.redirect_uri
        && verifies(&exchange.code_verifier, &challenge);
    if !matches {
        return Ok(None);
    }
    let token = format!("{OAUTH_TOKEN_PREFIX}{}", random_token());
    sqlx::query("UPDATE oauth_grants SET token_hash = ? WHERE id = ?")
        .bind(hash_token(&token))
        .bind(&grant_id)
        .execute(&mut **tx)
        .await?;
    Ok(Some(token))
}

pub async fn authenticate(db: &Db, plaintext: &str) -> Result<(Principal, Grant), StoreError> {
    let mut grant = {
        let mut conn = db.acquire().await?;
        let row = sqlx::query(AssertSqlSafe(format!(
            "{SELECT} JOIN users u ON u.id = g.user_id WHERE g.token_hash = ? AND u.disabled_at IS NULL"
        )))
        .bind(hash_token(plaintext))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(StoreError::Unauthenticated)?;
        Grant::from_row(&row)?
    };

    let now = OffsetDateTime::now_utc();
    let stale = timestamp(now - TOUCH_INTERVAL);
    if grant.last_used_at.as_ref().is_none_or(|used| *used < stale) {
        let used = timestamp(now);
        let mut tx = WriteTx::begin(db).await?;
        sqlx::query(
            "UPDATE oauth_grants SET last_used_at = ? WHERE id = ? AND (last_used_at IS NULL OR last_used_at < ?)",
        )
        .bind(&used)
        .bind(&grant.id)
        .bind(&stale)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        grant.last_used_at = Some(used);
    }

    let principal = Principal::Grant {
        user_id: grant.user_id.clone(),
        grant_id: grant.id.clone(),
    };
    Ok((principal, grant))
}

pub async fn list(conn: &mut SqliteConnection, user: &UserAccess, user_id: &str) -> Result<Vec<Grant>, StoreError> {
    let user = user.revalidate(conn).await?;
    if !user.may_manage(user_id) {
        return Err(StoreError::NotFound("user"));
    }
    sqlx::query(AssertSqlSafe(format!(
        "{SELECT} WHERE g.user_id = ? AND g.token_hash IS NOT NULL ORDER BY g.created_at, g.id"
    )))
    .bind(user_id)
    .fetch_all(conn)
    .await?
    .iter()
    .map(Grant::from_row)
    .collect()
}

pub async fn revoke(tx: &mut WriteTx, user: &UserAccess, grant_id: &str) -> Result<(), StoreError> {
    let user = user.revalidate(tx).await?;
    let owner: Option<String> = sqlx::query_scalar("SELECT user_id FROM oauth_grants WHERE id = ?")
        .bind(grant_id)
        .fetch_optional(&mut **tx)
        .await?;
    match owner {
        Some(owner) if user.may_manage(&owner) => {}
        _ => return Err(StoreError::NotFound("OAuth grant")),
    }
    sqlx::query("DELETE FROM oauth_grants WHERE id = ?")
        .bind(grant_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use rstest::rstest;

    use super::*;
    use crate::store::{account::user, testing::World};

    pub const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    pub const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    pub const REDIRECT: &str = "https://claude.example/api/mcp/auth_callback";

    fn input(redirect_uris: &[&str]) -> ClientInput {
        ClientInput {
            name: Some(" Claude ".into()),
            redirect_uris: redirect_uris.iter().map(|uri| uri.to_string()).collect(),
        }
    }

    async fn registered(world: &World, redirect_uris: &[&str]) -> Client {
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        let client = register(&mut tx, &input(redirect_uris)).await.unwrap();
        tx.commit().await.unwrap();
        client
    }

    fn approval(world: &World, client: &Client) -> Approval {
        Approval {
            client_id: client.id.clone(),
            redirect_uri: client.redirect_uris[0].clone(),
            code_challenge: CHALLENGE.into(),
            logbook_ids: vec![world.logbook.id.clone()],
        }
    }

    fn exchanging(client: &Client, code: &str) -> Exchange {
        Exchange {
            client_id: client.id.clone(),
            code: code.into(),
            redirect_uri: client.redirect_uris[0].clone(),
            code_verifier: VERIFIER.into(),
        }
    }

    async fn approved(world: &World, client: &Client) -> String {
        let user = world.user_access(&world.operator).await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        let code = approve(&mut tx, &user, &approval(world, client)).await.unwrap();
        tx.commit().await.unwrap();
        code
    }

    async fn exchanged(world: &World, exchange_: &Exchange) -> Option<String> {
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        let token = exchange(&mut tx, exchange_).await.unwrap();
        tx.commit().await.unwrap();
        token
    }

    pub async fn granted(world: &World) -> (Client, String) {
        let client = registered(world, &[REDIRECT]).await;
        let code = approved(world, &client).await;
        let token = exchanged(world, &exchanging(&client, &code)).await.unwrap();
        (client, token)
    }

    async fn count(world: &World, table: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&world.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn grants_a_token_that_reaches_its_logbooks() {
        let world = World::new().await;
        let client = registered(&world, &[REDIRECT]).await;
        assert_eq!(client.name, "Claude");
        let code = approved(&world, &client).await;
        assert!(code.starts_with(CODE_PREFIX));
        let user = world.user_access(&world.operator).await;
        let mut conn = world.db.acquire().await.unwrap();
        assert!(list(&mut conn, &user, &world.operator.id).await.unwrap().is_empty());
        drop(conn);

        let token = exchanged(&world, &exchanging(&client, &code)).await.unwrap();
        assert_eq!(token.strip_prefix(OAUTH_TOKEN_PREFIX).unwrap().len(), 64);
        assert_eq!(exchanged(&world, &exchanging(&client, &code)).await, None);

        let (principal, grant) = authenticate(&world.db, &token).await.unwrap();
        assert_eq!(
            (grant.client_name.as_str(), grant.redirect_uri.as_str()),
            ("Claude", REDIRECT)
        );
        assert_eq!(grant.logbook_ids, std::slice::from_ref(&world.logbook.id));
        assert!(grant.last_used_at.is_some());
        let mut conn = world.db.acquire().await.unwrap();
        let access = access::logbook(&mut conn, &principal, &world.logbook.id).await.unwrap();
        assert_eq!(access.user_id(), world.operator.id);
        assert!(matches!(
            access::user(&mut conn, &principal).await,
            Err(StoreError::Forbidden(_))
        ));
        assert!(matches!(
            access::admin(&mut conn, &principal).await,
            Err(StoreError::Forbidden(_))
        ));
        assert_eq!(list(&mut conn, &user, &world.operator.id).await.unwrap(), [grant]);
    }

    #[rstest]
    #[case::another_client(|e: &mut Exchange| e.client_id = new_id())]
    #[case::another_redirect(|e: &mut Exchange| e.redirect_uri.push('x'))]
    #[case::another_verifier(|e: &mut Exchange| e.code_verifier = "a".repeat(43))]
    #[case::a_short_verifier(|e: &mut Exchange| e.code_verifier = "abc".into())]
    #[tokio::test]
    async fn refuses_an_exchange_that_does_not_match_and_spends_the_code(#[case] change: fn(&mut Exchange)) {
        let world = World::new().await;
        let client = registered(&world, &[REDIRECT]).await;
        let code = approved(&world, &client).await;
        let mut wrong = exchanging(&client, &code);
        change(&mut wrong);
        assert_eq!(exchanged(&world, &wrong).await, None);
        assert_eq!(exchanged(&world, &exchanging(&client, &code)).await, None);
    }

    #[tokio::test]
    async fn refuses_an_expired_code() {
        let world = World::new().await;
        let client = registered(&world, &[REDIRECT]).await;
        let code = approved(&world, &client).await;
        sqlx::query("UPDATE oauth_codes SET expires_at = ?")
            .bind(timestamp(OffsetDateTime::now_utc() - Duration::seconds(1)))
            .execute(&world.db)
            .await
            .unwrap();
        assert_eq!(exchanged(&world, &exchanging(&client, &code)).await, None);
    }

    #[tokio::test]
    async fn refuses_an_approval_the_user_or_client_cannot_have() {
        let world = World::new().await;
        let client = registered(&world, &[REDIRECT]).await;
        let good = approval(&world, &client);
        let refused = [
            Approval {
                client_id: new_id(),
                ..good.clone()
            },
            Approval {
                redirect_uri: "https://elsewhere.example/callback".into(),
                ..good.clone()
            },
            Approval {
                code_challenge: "plain".into(),
                ..good.clone()
            },
            Approval {
                logbook_ids: vec![],
                ..good.clone()
            },
        ];
        let user = world.user_access(&world.operator).await;
        let outsider = world.user_access(&world.outsider).await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        for approval in &refused {
            let result = approve(&mut tx, &user, approval).await;
            assert!(
                matches!(result, Err(StoreError::NotFound(_) | StoreError::Invalid(_))),
                "{approval:?}: {result:?}"
            );
        }
        assert!(matches!(
            approve(&mut tx, &outsider, &good).await,
            Err(StoreError::NotFound("Logbook"))
        ));
    }

    #[tokio::test]
    async fn replaces_the_grant_when_the_client_is_authorized_again() {
        let world = World::new().await;
        let (client, token) = granted(&world).await;
        let code = approved(&world, &client).await;
        assert!(matches!(
            authenticate(&world.db, &token).await,
            Err(StoreError::Unauthenticated)
        ));
        let again = exchanged(&world, &exchanging(&client, &code)).await.unwrap();
        assert_ne!(again, token);
        authenticate(&world.db, &again).await.unwrap();
        assert_eq!(count(&world, "oauth_grants").await, 1);
    }

    #[tokio::test]
    async fn lets_the_user_or_an_admin_revoke() {
        let world = World::new().await;
        let (_, token) = granted(&world).await;
        let (_, grant) = authenticate(&world.db, &token).await.unwrap();
        let owner = world.user_access(&world.owner).await;
        let admin = world.user_access(&world.admin).await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        assert!(matches!(
            list(&mut tx, &owner, &world.operator.id).await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            revoke(&mut tx, &owner, &grant.id).await,
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(list(&mut tx, &admin, &world.operator.id).await.unwrap().len(), 1);
        revoke(&mut tx, &admin, &grant.id).await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            authenticate(&world.db, &token).await,
            Err(StoreError::Unauthenticated)
        ));
    }

    #[tokio::test]
    async fn disabling_the_user_removes_their_grants() {
        let world = World::new().await;
        let (_, token) = granted(&world).await;
        let admin = world.admin_access().await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        user::set_disabled(&mut tx, &admin, &world.operator.id, true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(count(&world, "oauth_grants").await, 0);
        assert!(matches!(
            authenticate(&world.db, &token).await,
            Err(StoreError::Unauthenticated)
        ));
    }

    #[rstest]
    #[case(&[], false)]
    #[case(&["https://claude.example/callback"], true)]
    #[case(&["http://localhost:3000/callback", "http://127.0.0.1/cb", "http://[::1]:9/cb"], true)]
    #[case(&["http://claude.example/callback"], false)]
    #[case(&["cursor://callback"], false)]
    #[case(&["https://claude.example/callback#fragment"], false)]
    #[case(&["not a url"], false)]
    #[case(&["https://a.example/"; 11], false)]
    #[tokio::test]
    async fn registers_https_and_loopback_redirects_only(#[case] redirect_uris: &[&str], #[case] accepted: bool) {
        let world = World::new().await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        let result = register(&mut tx, &input(redirect_uris)).await;
        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    #[rstest]
    #[case("https://claude.example/callback", "https://claude.example/callback", true)]
    #[case("https://claude.example/callback", "https://claude.example/callback?x=1", false)]
    #[case("https://claude.example/callback", "https://claude.example:8443/callback", false)]
    #[case("http://localhost:3000/callback", "http://localhost:49152/callback", true)]
    #[case("http://127.0.0.1/callback", "http://127.0.0.1:49152/callback", true)]
    #[case("http://localhost:3000/callback", "http://localhost:3000/other", false)]
    #[case("http://localhost:3000/callback", "http://127.0.0.1:3000/callback", false)]
    fn matches_redirects_exactly_but_for_a_loopback_port(
        #[case] registered: &str,
        #[case] asked: &str,
        #[case] allowed: bool,
    ) {
        let client = Client {
            id: new_id(),
            name: "c".into(),
            redirect_uris: vec![registered.into()],
            created_at: now(),
        };
        assert_eq!(client.allows(asked), allowed);
    }

    #[tokio::test]
    async fn forgets_clients_left_without_a_grant_for_a_day() {
        let world = World::new().await;
        let (granted_client, token) = granted(&world).await;
        let idle = registered(&world, &[REDIRECT]).await;
        let pending = registered(&world, &[REDIRECT]).await;
        approved(&world, &pending).await;
        let long_ago = timestamp(OffsetDateTime::now_utc() - IDLE_TTL - Duration::seconds(1));
        sqlx::query("UPDATE oauth_clients SET idle_since = ?")
            .bind(&long_ago)
            .execute(&world.db)
            .await
            .unwrap();
        sqlx::query("UPDATE oauth_codes SET expires_at = ?")
            .bind(&long_ago)
            .execute(&world.db)
            .await
            .unwrap();

        let fresh = registered(&world, &[REDIRECT]).await;
        let mut conn = world.db.acquire().await.unwrap();
        assert!(client(&mut conn, &idle.id).await.unwrap().is_none());
        assert!(client(&mut conn, &granted_client.id).await.unwrap().is_some());
        assert!(client(&mut conn, &fresh.id).await.unwrap().is_some());
        assert!(client(&mut conn, &pending.id).await.unwrap().is_some());
        drop(conn);
        assert_eq!(count(&world, "oauth_grants").await, 1);

        let (_, grant) = authenticate(&world.db, &token).await.unwrap();
        let user = world.user_access(&world.operator).await;
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        revoke(&mut tx, &user, &grant.id).await.unwrap();
        tx.commit().await.unwrap();
        registered(&world, &[REDIRECT]).await;
        let mut conn = world.db.acquire().await.unwrap();
        assert!(client(&mut conn, &granted_client.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn refuses_registrations_past_the_limit_of_idle_clients() {
        let world = World::new().await;
        let now = now();
        let mut tx = WriteTx::begin(&world.db).await.unwrap();
        for _ in 0..MAX_IDLE_CLIENTS {
            sqlx::query("INSERT INTO oauth_clients (id, name, redirect_uris, created_at, idle_since) VALUES (?, 'c', '[]', ?, ?)")
                .bind(new_id())
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        assert!(matches!(
            register(&mut tx, &input(&[REDIRECT])).await,
            Err(StoreError::Conflict(_))
        ));
    }
}
