import {
  useEffect,
  useRef,
  useState,
  type PointerEvent,
  type RefObject,
  type ReactNode,
} from 'react';
import { mdiClose } from '@mdi/js';
import { movePriority } from '../../shared/lib/api';
import { useT } from '../../shared/lib/i18n';
import type { Streamer } from '../../shared/lib/types';
import { IconButton, Empty } from '../../shared/ui/index';
import { pageScrollElement } from '../../shared/ui/pageScroll';

function itemName(item: string | Streamer) {
  return typeof item === 'string' ? item : item.name;
}

export function PriorityList<T extends string | Streamer>({
  items,
  label,
  empty,
  onChange,
  scrollContainer,
  children,
}: {
  items: T[];
  label: string;
  empty: string;
  onChange: (items: T[]) => void;
  scrollContainer: RefObject<HTMLElement | null>;
  children: (item: T) => ReactNode;
}) {
  const t = useT();
  const list = useRef<HTMLDivElement>(null);
  const drag = useRef<{
    item: T;
    items: T[];
    original: string;
    x: number;
    y: number;
    active: boolean;
  } | null>(null);
  const [preview, setPreview] = useState<{
    item: T;
    items: T[];
    x: number;
    y: number;
  } | null>(null);
  const [announcement, setAnnouncement] = useState('');
  const signature = JSON.stringify(items);
  const cancel = () => {
    drag.current = null;
    setPreview(null);
  };
  useEffect(() => {
    if (drag.current && drag.current.original !== signature) cancel();
    list.current?.querySelector<HTMLElement>(':focus')?.scrollIntoView({ block: 'nearest' });
  }, [signature]);
  function move(event: PointerEvent<HTMLDivElement>) {
    const current = drag.current;
    if (!current) return;
    if (!current.active && Math.hypot(event.clientX - current.x, event.clientY - current.y) < 5)
      return;
    current.active = true;
    const target = document
      .elementFromPoint(event.clientX, event.clientY)
      ?.closest<HTMLElement>('[data-position]');
    if (target && list.current?.contains(target)) {
      const from = current.items.indexOf(current.item);
      const to = Number(target.dataset.position);
      if (to !== from) current.items = movePriority(current.items, from, to);
    }
    const container = scrollContainer.current;
    const page = pageScrollElement();
    const viewport =
      page === document.scrollingElement
        ? { top: 0, bottom: window.innerHeight }
        : page.getBoundingClientRect();
    const scrolling = container && container.scrollHeight > container.clientHeight;
    const bounds = scrolling ? container.getBoundingClientRect() : viewport;
    const top = Math.max(bounds.top, viewport.top);
    const bottom = Math.min(bounds.bottom, viewport.bottom);
    const edge = Math.min(70, (bottom - top) / 3);
    const scrollBy = event.clientY < top + edge ? -12 : event.clientY > bottom - edge ? 12 : 0;
    // Reveal a clipped list edge before scrolling the rows inside it.
    const scrollList =
      scrolling && (scrollBy < 0 ? bounds.top >= viewport.top : bounds.bottom <= viewport.bottom);
    if (scrollBy) (scrollList ? container : page).scrollBy(0, scrollBy);
    setPreview({ item: current.item, items: current.items, x: event.clientX, y: event.clientY });
  }
  return (
    <>
      <p id="priority-instructions" className="sr-only">
        {t('reorder_help')}
      </p>
      <div
        ref={list}
        role="list"
        tabIndex={-1}
        aria-label={label}
        onPointerMove={move}
        onPointerUp={() => {
          const current = drag.current;
          if (current?.active && current.original === signature) onChange(current.items);
          cancel();
        }}
        onPointerCancel={cancel}
        onLostPointerCapture={cancel}
        onKeyDown={(event) => {
          if (event.key === 'Escape') cancel();
        }}
      >
        {(preview?.items ?? items).map((item, index) => (
          <div
            className={`row group ${preview?.item === item ? 'opacity-40' : ''}`}
            data-position={index}
            data-game={typeof item === 'string' ? item : undefined}
            data-streamer={typeof item === 'string' ? undefined : item.login}
            key={typeof item === 'string' ? item : item.id}
            role="listitem"
          >
            <button
              type="button"
              className="drag-handle"
              aria-label={t('reorder_item', { item: itemName(item) })}
              aria-describedby="priority-instructions"
              title={t('reorder_item', { item: itemName(item) })}
              onPointerDown={(event) => {
                if (event.button !== 0 || !event.isPrimary) return;
                event.preventDefault();
                // Capture on the stable list: moving a row can release its capture.
                list.current?.focus({ preventScroll: true });
                list.current?.setPointerCapture(event.pointerId);
                drag.current = {
                  item,
                  items,
                  original: signature,
                  x: event.clientX,
                  y: event.clientY,
                  active: false,
                };
              }}
              onKeyDown={(event) => {
                if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
                event.preventDefault();
                const target = Math.max(
                  0,
                  Math.min(items.length - 1, index + (event.key === 'ArrowUp' ? -1 : 1)),
                );
                onChange(movePriority(items, index, target));
                setAnnouncement(
                  t('reordered_item', {
                    item: itemName(item),
                    position: target + 1,
                    total: items.length,
                  }),
                );
              }}
            >
              <span aria-hidden="true" />
            </button>
            {children(item)}
            <IconButton
              path={mdiClose}
              label={t('remove_item', { item: itemName(item) })}
              onClick={() => onChange(items.filter((_, position) => position !== index))}
            />
          </div>
        ))}
      </div>
      {!items.length && <Empty title={empty} />}
      <span className="sr-only" role="status">
        {announcement}
      </span>
      {preview && (
        <div
          aria-hidden="true"
          className="pointer-events-none fixed z-50 max-w-64 rounded border border-control bg-raised px-4 py-3 text-[13px] shadow-lg"
          style={{ left: preview.x + 12, top: preview.y - 12 }}
        >
          {itemName(preview.item)}
        </div>
      )}
    </>
  );
}
