<script lang="ts">
    import { page } from '$app/state';
    import { m } from '#lib/paraglide/messages.js';

    let { children } = $props();

    const tabs = $derived([
        { href: '/settings/tokens', label: m.settings_tokens_tab_api() },
        { href: '/settings/tokens/oauth', label: m.settings_tokens_tab_oauth() }
    ]);
</script>

<nav aria-label={m.settings_tokens_tabs()} class="grid grid-cols-2 gap-1.5">
    {#each tabs as tab (tab.href)}
        <a
            href={tab.href}
            aria-current={page.url.pathname === tab.href ? 'page' : undefined}
            class={[
                'flex h-9 items-center justify-center rounded-md border text-sm no-underline',
                page.url.pathname === tab.href
                    ? 'border-accent bg-selected font-semibold text-accent'
                    : 'border-border bg-bg text-text'
            ]}
        >
            {tab.label}
        </a>
    {/each}
</nav>

{@render children()}
