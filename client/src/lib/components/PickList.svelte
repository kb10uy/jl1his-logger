<script
    lang="ts"
    generics="T extends { id: string; name: string; archived_at: string | null; favorite: boolean }"
>
    import { goto } from '$app/navigation';
    import Icon from '#lib/components/ui/Icon.svelte';
    import { matchesFilter } from '#lib/filter.ts';
    import { m } from '#lib/paraglide/messages.js';

    let {
        label,
        items,
        selected,
        href,
        detail,
        search,
        placeholder,
        empty,
        onfavorite,
        class: className = ''
    }: {
        label: string;
        items: T[];
        selected: string | undefined;
        href: (item: T) => string;
        detail: (item: T) => string;
        search: (item: T) => (string | null)[];
        placeholder: string;
        empty: string;
        onfavorite: (item: T, favorite: boolean) => void;
        class?: string;
    } = $props();

    let query = $state('');
    let archivedOpen = $state(false);

    const filtering = $derived(query.trim() !== '');
    const matching = $derived(items.filter((item) => matchesFilter(search(item), query)));
    const active = $derived(matching.filter((item) => item.archived_at === null));
    const archived = $derived(matching.filter((item) => item.archived_at !== null));
    const total = $derived(items.filter((item) => item.archived_at === null).length);

    $effect(() => {
        if (filtering || items.some((i) => i.id === selected && i.archived_at !== null)) {
            archivedOpen = true;
        }
    });

    function onkeydown(e: KeyboardEvent) {
        if (e.key === 'Enter' && active.length === 1) goto(href(active[0]));
    }
</script>

{#snippet row(item: T)}
    <div
        class={[
            'flex border-b border-surface-2',
            item.id === selected
                ? 'bg-surface-2 shadow-[inset_3px_0_0_var(--accent)]'
                : 'hover:bg-surface-2/60'
        ]}
    >
        <button
            type="button"
            aria-pressed={item.favorite}
            aria-label={m.favorite_item({ name: item.name })}
            onclick={() => onfavorite(item, !item.favorite)}
            class="flex w-11 shrink-0 items-center justify-center bg-none md:w-8"
        >
            <Icon
                name={item.favorite ? 'starred' : 'star'}
                size={16}
                class={item.favorite ? 'text-warn' : 'text-muted'}
            />
        </button>
        <a
            href={href(item)}
            aria-current={item.id === selected ? 'page' : undefined}
            class={[
                'flex h-14 min-w-0 flex-1 items-center gap-2 pr-3 text-base no-underline md:h-8 md:text-sm',
                item.id === selected
                    ? 'font-semibold text-accent'
                    : item.archived_at === null
                      ? 'text-text'
                      : 'text-muted'
            ]}
        >
            <span class="min-w-0 flex-1 truncate">{item.name}</span>
            <span class="shrink-0 font-mono text-sm font-normal text-muted md:text-2xs">
                {detail(item)}
            </span>
        </a>
    </div>
{/snippet}

<section
    aria-label={label}
    class={[
        'flex min-w-0 flex-col overflow-hidden rounded-lg border border-border bg-surface md:sticky md:top-[73px] md:max-h-[calc(100dvh-97px)]',
        className
    ]}
>
    <div class="flex flex-col gap-1.5 border-b border-border p-2">
        <div
            class="flex h-10 items-center gap-2 rounded-lg border border-border bg-bg px-3 focus-within:outline-2 focus-within:outline-offset-1 focus-within:outline-info md:h-8 md:rounded-md md:px-2.5"
        >
            <Icon name="search" size={16} class="text-muted" />
            <input
                type="search"
                aria-label={m.stations_filter_label()}
                bind:value={query}
                {onkeydown}
                {placeholder}
                spellcheck="false"
                autocomplete="off"
                autocapitalize="off"
                class="min-w-0 flex-1 border-0 bg-transparent text-base outline-none md:text-sm"
            />
        </div>
        {#if filtering}
            <span class="px-0.5 text-2xs text-muted" aria-live="polite">
                {m.stations_filter_count({ shown: active.length, total })}
            </span>
        {/if}
    </div>
    <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain">
        {#each active as item (item.id)}
            {@render row(item)}
        {:else}
            <p class="px-3 py-4 text-sm text-muted">
                {filtering ? m.stations_filter_none({ query: query.trim() }) : empty}
            </p>
        {/each}
        {#if archived.length > 0}
            <details bind:open={archivedOpen}>
                <summary
                    class="flex h-14 cursor-pointer items-center px-3 text-2xs text-muted md:h-8"
                >
                    {m.stations_archived_count({ count: archived.length })}
                </summary>
                {#each archived as item (item.id)}
                    {@render row(item)}
                {/each}
            </details>
        {/if}
    </div>
</section>
