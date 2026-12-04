<script lang="ts">
    import { onMount } from 'svelte';
    import * as api from '#lib/api/api.ts';
    import type { OAuthGrant } from '#lib/api/types.ts';
    import SettingsSection from '#lib/components/SettingsSection.svelte';
    import Button from '#lib/components/ui/Button.svelte';
    import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
    import { m } from '#lib/paraglide/messages.js';
    import { session } from '#lib/state/session.svelte.ts';
    import { toasts } from '#lib/state/toast.svelte.ts';

    let grants = $state<OAuthGrant[] | undefined>(undefined);
    let removing = $state<OAuthGrant | undefined>(undefined);
    let confirming = $state(false);

    const address = `${location.origin}/mcp`;
    const logbookNames = (ids: string[]) =>
        ids
            .map((id) => session.logbook(id)?.name ?? m.settings_tokens_another_logbook())
            .join(', ');

    onMount(() => {
        api.oauthGrants()
            .then((found) => (grants = found))
            .catch((e) => toasts.error((e as Error).message));
    });

    async function remove() {
        const grant = removing;
        if (grant === undefined) return;
        try {
            await api.revokeOAuthGrant(grant.id);
            grants = (grants ?? []).filter((g) => g.id !== grant.id);
            toasts.show(m.settings_oauth_removed({ name: grant.client_name }));
        } catch (e) {
            toasts.error((e as Error).message);
        }
    }
</script>

<SettingsSection title={m.settings_oauth_title()} padded={false}>
    <div class="flex flex-col gap-2 border-b border-border px-3 py-3 text-sm">
        <p class="text-muted">{m.settings_oauth_lead()}</p>
        <p class="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span class="text-2xs text-muted">{m.settings_oauth_address()}</span>
            <code class="font-mono break-all select-all">{address}</code>
        </p>
    </div>
    <table class="w-full border-collapse text-sm">
        <thead>
            <tr class="text-left text-2xs text-muted">
                <th scope="col" class="border-b border-border px-3 py-1.5 font-medium">
                    {m.settings_oauth_client()}
                </th>
                <th scope="col" class="border-b border-border px-3 py-1.5 font-medium">
                    {m.settings_tokens_logbooks()}
                </th>
                <th
                    scope="col"
                    class="border-b border-border px-3 py-1.5 font-medium max-md:hidden"
                >
                    {m.settings_oauth_granted()}
                </th>
                <th scope="col" class="border-b border-border px-3 py-1.5 font-medium">
                    {m.settings_tokens_last_used()}
                </th>
                <th scope="col" class="border-b border-border px-3 py-1.5">
                    <span class="sr-only">{m.settings_tokens_actions()}</span>
                </th>
            </tr>
        </thead>
        <tbody>
            {#each grants ?? [] as grant (grant.id)}
                <tr class="border-b border-surface-2 last:border-b-0">
                    <td class="px-3 py-1.5">
                        <span class="block">{grant.client_name}</span>
                        <span class="block font-mono text-2xs break-all text-muted">
                            {grant.redirect_host}
                        </span>
                    </td>
                    <td class="px-3 py-1.5">{logbookNames(grant.logbook_ids)}</td>
                    <td class="px-3 py-1.5 font-mono text-muted max-md:hidden">
                        {grant.created_at.slice(0, 10)}
                    </td>
                    <td class="px-3 py-1.5 font-mono text-muted">
                        {grant.last_used_at?.slice(0, 10) ?? m.settings_never()}
                    </td>
                    <td class="px-3 py-1 text-right">
                        <Button
                            size="sm"
                            variant="danger"
                            onclick={() => {
                                removing = grant;
                                confirming = true;
                            }}
                        >
                            {m.settings_oauth_remove()}
                        </Button>
                    </td>
                </tr>
            {:else}
                <tr>
                    <td colspan="5" class="px-3 py-4 text-muted">
                        {grants === undefined ? m.common_loading() : m.settings_oauth_none()}
                    </td>
                </tr>
            {/each}
        </tbody>
    </table>
</SettingsSection>

<ConfirmDialog
    bind:open={confirming}
    title={m.settings_oauth_remove_title()}
    description={m.settings_oauth_remove_description({ name: removing?.client_name ?? '' })}
    confirm={m.settings_oauth_remove()}
    danger
    onconfirm={remove}
/>
