import { m } from '#lib/paraglide/messages.js';
import { query, request } from './client.ts';
import type {
    AdminLogbook,
    AdminUser,
    Area,
    Batch,
    BatchPage,
    BulkChange,
    Encoding,
    ExportOutcome,
    ExportState,
    Exported,
    ExportKind,
    FavoriteFrequency,
    Fields,
    FrequencyInput,
    ImportSource,
    Instrument,
    InstrumentInput,
    LengthUnit,
    Logbook,
    LogbookRole,
    Lookup,
    Me,
    Member,
    MergeReport,
    NewReport,
    Outcome,
    Page,
    Passkey,
    Qso,
    ReferenceVersion,
    Saved,
    ServerVersion,
    OAuthAuthorization,
    OAuthGrant,
    Session,
    SplitExported,
    Station,
    StationInput,
    Subdivision,
    Target,
    Unencodable,
    Token
} from './types.ts';
import {
    authenticationJson,
    creationOptions,
    registrationJson,
    requestOptions
} from './webauthn.ts';

interface Ceremony {
    ceremony: string;
    options: unknown;
}

export const me = () => request<Me>('GET', '/api/me');

export async function signIn(): Promise<Me> {
    const { ceremony, options } = await request<Ceremony>('POST', '/api/auth/login/start');
    const credential = (await navigator.credentials.get(
        requestOptions(options)
    )) as PublicKeyCredential | null;
    if (credential === null) throw new Error(m.passkey_not_chosen());
    return request<Me>('POST', '/api/auth/login/finish', {
        body: { ceremony, credential: authenticationJson(credential) }
    });
}

export async function startRegistration(token: string) {
    return request<Ceremony & { callsign: string }>('POST', '/api/auth/register/start', {
        body: { token }
    });
}

export async function finishRegistration(
    ceremony: Ceremony & { callsign: string },
    name: string
): Promise<Me> {
    const credential = (await navigator.credentials.create(
        creationOptions(ceremony.options)
    )) as PublicKeyCredential | null;
    if (credential === null) throw new Error(m.passkey_not_created());
    return request<Me>('POST', '/api/auth/register/finish', {
        body: { ceremony: ceremony.ceremony, credential: registrationJson(credential), name }
    });
}

export const signOut = () => request<void>('POST', '/api/auth/logout');

const ofUser = (path: string, userId?: string) =>
    userId === undefined ? path : `${path}?user_id=${encodeURIComponent(userId)}`;

export const passkeys = (userId?: string) =>
    request<Passkey[]>('GET', ofUser('/api/passkeys', userId));

export async function addPasskey(name: string): Promise<Passkey> {
    const { ceremony, options } = await request<Ceremony>('POST', '/api/passkeys/register/start');
    const credential = (await navigator.credentials.create(
        creationOptions(options)
    )) as PublicKeyCredential | null;
    if (credential === null) throw new Error(m.passkey_not_created());
    return request<Passkey>('POST', '/api/passkeys/register/finish', {
        body: { ceremony, credential: registrationJson(credential), name }
    });
}

export const deletePasskey = (id: string) =>
    request<void>('DELETE', `/api/passkeys/${encodeURIComponent(id)}`);

export const sessions = (userId?: string) =>
    request<Session[]>('GET', ofUser('/api/sessions', userId));

export const revokeSession = (id: string) =>
    request<void>('DELETE', `/api/sessions/${encodeURIComponent(id)}`);

export const version = () => request<ServerVersion>('GET', '/api/version');

export const references = () => request<ReferenceVersion[]>('GET', '/api/reference');

export const installCty = (archive: Blob) =>
    request<ReferenceVersion>('PUT', '/api/reference/cty', { raw: archive });

export const subdivisions = (dxcc: number) =>
    request<Subdivision[]>('GET', `/api/reference/subdivisions/${dxcc}`);

export const tokens = (userId?: string) => request<Token[]>('GET', ofUser('/api/tokens', userId));

export interface TokenRequest {
    name: string;
    logbook_ids: string[];
}

export const issueToken = (token: TokenRequest) =>
    request<{ token: Token; plaintext: string }>('POST', '/api/tokens', { body: token });

export const revokeToken = (id: string) =>
    request<void>('DELETE', `/api/tokens/${encodeURIComponent(id)}`);

export const oauthGrants = (userId?: string) =>
    request<OAuthGrant[]>('GET', ofUser('/api/oauth/grants', userId));

export const revokeOAuthGrant = (id: string) =>
    request<void>('DELETE', `/api/oauth/grants/${encodeURIComponent(id)}`);

export const oauthAuthorization = (parameters: URLSearchParams) =>
    request<OAuthAuthorization>('GET', `/api/oauth/authorize?${parameters}`);

export const approveOAuth = (parameters: URLSearchParams, logbookIds: string[]) =>
    request<{ redirect: string }>('POST', '/api/oauth/authorize', {
        body: { ...Object.fromEntries(parameters), logbook_ids: logbookIds }
    });

export const favoriteFrequencies = () => request<FavoriteFrequency[]>('GET', '/api/frequencies');

export const addFavoriteFrequency = (input: FrequencyInput) =>
    request<FavoriteFrequency>('POST', '/api/frequencies', { body: input });

export const removeFavoriteFrequency = (id: string) =>
    request<void>('DELETE', `/api/frequencies/${encodeURIComponent(id)}`);

export const logbooks = () => request<Logbook[]>('GET', '/api/logbooks');

export const adminLogbooks = () => request<AdminLogbook[]>('GET', '/api/admin/logbooks');

export const createLogbook = (input: { name: string; owner: string }) =>
    request<AdminLogbook>('POST', '/api/admin/logbooks', { body: input });

export const deleteLogbook = (id: string) =>
    request<void>('DELETE', `/api/admin/logbooks/${encodeURIComponent(id)}`);

export const addOwner = (id: string, input: { callsign: string; reason: string }) =>
    request<AdminLogbook>('POST', `/api/admin/logbooks/${encodeURIComponent(id)}/owners`, {
        body: input
    });

export const adminUsers = () => request<AdminUser[]>('GET', '/api/admin/users');

const adminUser = (id: string) => `/api/admin/users/${encodeURIComponent(id)}`;

export const getAdminUser = (id: string) => request<AdminUser>('GET', adminUser(id));

export const createUser = (input: { callsign: string; role: AdminUser['role'] }) =>
    request<AdminUser>('POST', '/api/admin/users', { body: input });

export const setUserRole = (id: string, role: AdminUser['role']) =>
    request<AdminUser>('PUT', `${adminUser(id)}/role`, { body: { role } });

export const setUserDisabled = (id: string, disabled: boolean) =>
    request<AdminUser>(disabled ? 'POST' : 'DELETE', `${adminUser(id)}/disable`);

export const issueRegistration = (id: string) =>
    request<{ url: string }>('POST', `${adminUser(id)}/registration`);

const base = (logbook: string) => `/api/logbooks/${encodeURIComponent(logbook)}`;

export const setLogbookSettings = (logbook: string, settings: { name: string; area_field: Area }) =>
    request<Logbook>('PUT', `${base(logbook)}/settings`, { body: settings });

export const stations = (logbook: string) => request<Station[]>('GET', `${base(logbook)}/stations`);

const station = (logbook: string, id: string) =>
    `${base(logbook)}/stations/${encodeURIComponent(id)}`;

export const createStation = (logbook: string, input: StationInput) =>
    request<Station>('POST', `${base(logbook)}/stations`, { body: input });

export const updateStation = (logbook: string, id: string, input: StationInput) =>
    request<Station>('PUT', station(logbook, id), { body: input });

export const archiveStation = (logbook: string, id: string, archived: boolean) =>
    request<Station>(archived ? 'POST' : 'DELETE', `${station(logbook, id)}/archive`);
export const favoriteStation = (logbook: string, id: string, favorite: boolean) =>
    request<Station>(favorite ? 'POST' : 'DELETE', `${station(logbook, id)}/favorite`);

export interface Range {
    from?: string;
    until?: string;
}

export const previewRewrite = (logbook: string, id: string, range: Range) =>
    request<{ count: number }>('GET', `${station(logbook, id)}/rewrite${query({ ...range })}`);

export const rewrite = (logbook: string, id: string, range: Range, count: number) =>
    request<{ count: number }>('POST', `${station(logbook, id)}/rewrite`, {
        body: { ...range, count }
    });

export const instruments = (logbook: string) =>
    request<Instrument[]>('GET', `${base(logbook)}/instruments`);

const instrument = (logbook: string, id: string) =>
    `${base(logbook)}/instruments/${encodeURIComponent(id)}`;

export const createInstrument = (logbook: string, input: InstrumentInput) =>
    request<Instrument>('POST', `${base(logbook)}/instruments`, { body: input });

export const updateInstrument = (logbook: string, id: string, input: InstrumentInput) =>
    request<Instrument>('PUT', instrument(logbook, id), { body: input });

export const archiveInstrument = (logbook: string, id: string, archived: boolean) =>
    request<Instrument>(archived ? 'POST' : 'DELETE', `${instrument(logbook, id)}/archive`);
export const favoriteInstrument = (logbook: string, id: string, favorite: boolean) =>
    request<Instrument>(favorite ? 'POST' : 'DELETE', `${instrument(logbook, id)}/favorite`);

export const previewInstrumentRewrite = (logbook: string, id: string, range: Range) =>
    request<{ count: number }>('GET', `${instrument(logbook, id)}/rewrite${query({ ...range })}`);

export const rewriteInstrument = (logbook: string, id: string, range: Range, count: number) =>
    request<{ count: number }>('POST', `${instrument(logbook, id)}/rewrite`, {
        body: { ...range, count }
    });

export const members = (logbook: string) => request<Member[]>('GET', `${base(logbook)}/members`);

export const setMember = (logbook: string, callsign: string, role: LogbookRole) =>
    request<Member[]>('PUT', `${base(logbook)}/members/${encodeURIComponent(callsign)}`, {
        body: { role }
    });

export const removeMember = (logbook: string, callsign: string) =>
    request<void>('DELETE', `${base(logbook)}/members/${encodeURIComponent(callsign)}`);

export interface Search {
    q?: string;
    sort?: string;
    cursor?: string | null;
    limit?: number;
}

export const searchQsos = (logbook: string, search: Search, signal?: AbortSignal) =>
    request<Page>('GET', `${base(logbook)}/qsos${query({ ...search })}`, { signal });

export const targets = (logbook: string, q: string) =>
    request<{ qsos: Target[] }>('GET', `${base(logbook)}/targets${query({ q })}`);

export const getQso = (logbook: string, id: string) =>
    request<Qso>('GET', `${base(logbook)}/qsos/${encodeURIComponent(id)}`);

export const createQso = (
    logbook: string,
    id: string,
    stationId: string,
    instrumentId: string | null,
    fields: Fields
) =>
    request<Saved>('POST', `${base(logbook)}/qsos`, {
        body: { id, station_id: stationId, instrument_id: instrumentId, fields }
    });

export const updateQso = (
    logbook: string,
    id: string,
    revision: number,
    stationId: string,
    instrumentId: string | null,
    fields: Fields
) =>
    request<Saved>('PUT', `${base(logbook)}/qsos/${encodeURIComponent(id)}`, {
        body: { station_id: stationId, instrument_id: instrumentId, fields },
        revision
    });

export const deleteQso = (logbook: string, id: string, revision: number) =>
    request<Qso>('DELETE', `${base(logbook)}/qsos/${encodeURIComponent(id)}`, { revision });

export interface Candidate {
    band: string;
    mode: string;
    qso_date: string;
    time_on: string;
}

export const lookup = (
    logbook: string,
    call: string,
    candidate?: Candidate,
    signal?: AbortSignal
) => request<Lookup>('GET', `${base(logbook)}/lookup${query({ call, ...candidate })}`, { signal });

export const bulkUpdate = (logbook: string, qsos: Target[], change: BulkChange) =>
    request<Outcome>('POST', `${base(logbook)}/bulk`, { body: { qsos, ...change } });

export interface ExportRequest {
    kind: ExportKind;
    q?: string;
    park?: string;
    length?: LengthUnit;
    encoding?: Encoding;
    unencodable?: Unencodable;
}

export const createExport = (logbook: string, req: ExportRequest) =>
    request<Exported>('POST', `${base(logbook)}/exports`, { body: req });

export const createSplitExport = (logbook: string, req: ExportRequest & { split: string[] }) =>
    request<SplitExported>('POST', `${base(logbook)}/exports/split`, { body: req });

export const batches = (
    logbook: string,
    page: { state: ExportState; limit: number; after?: string }
) => request<BatchPage>('GET', `${base(logbook)}/exports${query({ ...page })}`);

export const applyBatch = (logbook: string, id: string) =>
    request<Outcome>('POST', `${base(logbook)}/exports/${encodeURIComponent(id)}/apply`);

export const dismissBatch = (logbook: string, id: string) =>
    request<Batch>('POST', `${base(logbook)}/exports/${encodeURIComponent(id)}/dismiss`);

export const restoreBatch = (logbook: string, id: string) =>
    request<Batch>('DELETE', `${base(logbook)}/exports/${encodeURIComponent(id)}/dismiss`);

export const applyExport = (logbook: string, exportId: string) =>
    request<ExportOutcome>('POST', `${base(logbook)}/exports/apply`, {
        body: { export_id: exportId }
    });

export const dismissExport = (logbook: string, exportId: string) =>
    request<{ batches: number }>('POST', `${base(logbook)}/exports/dismiss`, {
        body: { export_id: exportId }
    });

export interface ImportRequest {
    station_id?: string;
    instrument_id?: string;
    format: 'adi' | 'adx';
    length?: LengthUnit;
    encoding?: Encoding;
    apply: boolean;
}

export function importAdif(
    logbook: string,
    source: 'new',
    req: ImportRequest,
    file: Blob
): Promise<NewReport>;
export function importAdif(
    logbook: string,
    source: Exclude<ImportSource, 'new'>,
    req: ImportRequest,
    file: Blob
): Promise<MergeReport>;
export function importAdif(logbook: string, source: ImportSource, req: ImportRequest, file: Blob) {
    const params = query({ source, ...req, apply: req.apply ? 'true' : undefined });
    return request<NewReport | MergeReport>('POST', `${base(logbook)}/imports${params}`, {
        raw: file
    });
}

export const eventsUrl = (logbook: string, after?: number) =>
    `${base(logbook)}/events${query({ after })}`;
