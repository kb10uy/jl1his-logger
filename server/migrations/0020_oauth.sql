CREATE TABLE oauth_clients (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    redirect_uris TEXT NOT NULL,
    created_at TEXT NOT NULL,
    idle_since TEXT NOT NULL
);

CREATE TABLE oauth_grants (
    id TEXT PRIMARY KEY NOT NULL,
    client_id TEXT NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    redirect_uri TEXT NOT NULL,
    token_hash BLOB UNIQUE,
    created_at TEXT NOT NULL,
    last_used_at TEXT,
    UNIQUE (client_id, user_id)
);

CREATE INDEX oauth_grants_user_id ON oauth_grants (user_id);

CREATE TABLE oauth_grant_scopes (
    grant_id TEXT NOT NULL REFERENCES oauth_grants (id) ON DELETE CASCADE,
    logbook_id TEXT NOT NULL REFERENCES logbooks (id) ON DELETE CASCADE,
    PRIMARY KEY (grant_id, logbook_id)
);

CREATE TABLE oauth_codes (
    code_hash BLOB PRIMARY KEY NOT NULL,
    grant_id TEXT NOT NULL UNIQUE REFERENCES oauth_grants (id) ON DELETE CASCADE,
    code_challenge TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE TRIGGER oauth_grants_idle AFTER DELETE ON oauth_grants
BEGIN
    UPDATE oauth_clients SET idle_since = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = OLD.client_id;
END;
