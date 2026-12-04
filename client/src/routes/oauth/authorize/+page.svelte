<script lang="ts">
    import { onMount } from 'svelte';
    import { page } from '$app/state';
    import * as api from '#lib/api/api.ts';
    import PageTitle from '#lib/components/PageTitle.svelte';
    import Button from '#lib/components/ui/Button.svelte';
    import { roleLabel } from '#lib/i18n.ts';
    import { m } from '#lib/paraglide/messages.js';
    import { lastLogbook, session } from '#lib/state/session.svelte.ts';

    interface Asked {
        client_name: string;
        redirect_host: string;
        deny: string;
    }

    let asked = $state<Asked | undefined>(undefined);
    let error = $state<string | undefined>(undefined);
    let leaving = $state(false);
    let busy = $state(false);
    let chosen = $state<string[]>(
        session.logbook(lastLogbook() ?? '') ? [lastLogbook() ?? ''] : []
    );

    const parameters = new URLSearchParams(page.url.search);
    const logbookIds = $derived(chosen.filter((id) => session.logbook(id)));

    function leave(to: string) {
        leaving = true;
        location.assign(to);
    }

    onMount(async () => {
        try {
            const answer = await api.oauthAuthorization(parameters);
            if ('redirect' in answer) leave(answer.redirect);
            else asked = answer;
        } catch (e) {
            error = (e as Error).message;
        }
    });

    function toggle(id: string, on: boolean) {
        chosen = on ? [...chosen, id] : chosen.filter((c) => c !== id);
    }

    async function allow(event: Event) {
        event.preventDefault();
        if (logbookIds.length === 0) return;
        busy = true;
        error = undefined;
        try {
            leave((await api.approveOAuth(parameters, logbookIds)).redirect);
        } catch (e) {
            error = (e as Error).message;
            busy = false;
        }
    }
</script>

<PageTitle title={m.oauth_title()} />

<main class="flex min-h-dvh items-center justify-center p-4">
    <form
        class="flex w-full max-w-md flex-col gap-4 rounded-lg border border-border bg-surface p-6"
        onsubmit={allow}
    >
        <p class="font-logo text-sm font-semibold text-muted">JL1HIS Logger</p>
        {#if leaving}
            <p class="text-muted">{m.oauth_returning()}</p>
        {:else if asked === undefined}
            {#if error}
                <h1 class="text-lg font-semibold">{m.oauth_failed()}</h1>
                <p role="alert" class="text-sm text-error-text">{error}</p>
            {:else}
                <p class="text-muted">{m.common_loading()}</p>
            {/if}
        {:else}
            <div class="flex flex-col gap-2">
                <h1 class="text-lg font-semibold">
                    {m.oauth_heading({ name: asked.client_name })}
                </h1>
                <p class="rounded-md bg-surface-2 px-3 py-2 font-mono text-base break-all">
                    {asked.redirect_host}
                </p>
                <p class="text-sm text-muted">
                    {m.oauth_returns_to({ host: asked.redirect_host })}
                </p>
            </div>
            <p class="text-sm">{m.oauth_can({ callsign: session.me?.callsign ?? '' })}</p>
            {#if session.logbooks.length === 0}
                <p class="text-sm text-error-text">{m.oauth_no_logbooks()}</p>
            {:else}
                <fieldset class="flex flex-col gap-2">
                    <legend class="mb-2 eyebrow">{m.oauth_logbooks()}</legend>
                    {#each session.logbooks as logbook (logbook.id)}
                        <label class="flex cursor-pointer items-center gap-2 text-sm">
                            <input
                                type="checkbox"
                                name="oauth-logbook"
                                checked={logbookIds.includes(logbook.id)}
                                onchange={(e) => toggle(logbook.id, e.currentTarget.checked)}
                            />
                            <span class="font-semibold">{logbook.name}</span>
                            <span class="text-2xs text-muted">{roleLabel(logbook.role)}</span>
                        </label>
                    {/each}
                </fieldset>
            {/if}
            {#if error}
                <p role="alert" class="text-sm text-error-text">{error}</p>
            {/if}
            <div class="flex items-center justify-end gap-2">
                <Button disabled={busy} onclick={() => leave(asked?.deny ?? '/')}
                    >{m.oauth_deny()}</Button
                >
                <Button type="submit" variant="primary" disabled={busy || logbookIds.length === 0}
                    >{busy ? m.oauth_allowing() : m.oauth_allow()}</Button
                >
            </div>
            <p class="text-2xs text-muted">{m.oauth_remove_hint()}</p>
        {/if}
    </form>
</main>
