import { Link } from '../../app/accountNavigation';
import { useCallback, useEffect, useState } from 'react';
import { Icon } from '@mdi/react';
import { mdiAccountMultipleOutline, mdiCheck } from '@mdi/js';
import { useAccounts } from '../../app/accounts';
import { useMiner } from '../../app/MinerProvider';
import AccountIdentity, { AccountStatus } from './Account';
import { accountName } from './profile';
import { useT } from '../../shared/lib/i18n';
import { Art, Search } from '../../shared/ui';
import AnchoredPopover from '../../shared/ui/AnchoredPopover';

export default function AccountSwitcher({ compact = false }: { compact?: boolean }) {
  const { overview, selected, select } = useAccounts();
  const { data } = useMiner();
  const [open, setOpen] = useState(false);
  const [search, setSearch] = useState('');
  const close = useCallback(() => {
    setOpen(false);
    setSearch('');
  }, []);
  const t = useT();
  const accounts = overview?.accounts ?? [];
  useEffect(() => {
    if (accounts.length <= 1) close();
  }, [accounts.length, close]);
  const query = search.toLocaleLowerCase();
  const current = accounts.find((account) => account.id === selected);
  const triggerClass = `account-trigger flex min-h-11 w-full min-w-0 items-center gap-2 rounded text-start ${compact ? '' : 'mt-1'}`;
  const identity = (
    <>
      {current && data?.login.profile ? (
        <span className="min-w-0 flex-1">
          <AccountIdentity compact profile={data.login.profile} name={current.label || undefined} />
        </span>
      ) : current ? (
        <Art url={current.avatar_url} className="size-9! rounded-full! lg:size-8!" />
      ) : (
        <Icon path={mdiAccountMultipleOutline} className="mdi-icon" />
      )}
      {!data?.login.profile && (
        <span className="min-w-0 flex-1 truncate">
          {current ? accountName(current) || t('account') : t('accounts')}
        </span>
      )}
    </>
  );
  if (accounts.length <= 1)
    return (
      <Link
        to="/settings#account"
        className={triggerClass}
        aria-label={t('accounts_manage')}
        title={t('accounts_manage')}
      >
        {identity}
      </Link>
    );
  return (
    <AnchoredPopover
      label={t('accounts_switch')}
      icon={mdiAccountMultipleOutline}
      open={open}
      maxHeight={460}
      onToggle={() => setOpen(!open)}
      onClose={close}
      triggerClass={triggerClass}
      triggerContent={identity}
    >
      {accounts.length > 6 && (
        <div className="shrink-0 p-3">
          <Search value={search} onChange={setSearch} label={t('accounts_search')} />
        </div>
      )}
      <div className="min-h-0 overflow-y-auto overscroll-contain p-1">
        {accounts
          .filter((account) => !query || accountName(account).toLocaleLowerCase().includes(query))
          .map((account) => (
            <button
              key={account.id}
              type="button"
              aria-pressed={account.id === selected}
              className="flex min-h-14 w-full items-center gap-3 rounded px-3 py-2 text-start hover:bg-field"
              onClick={() => {
                select(account.id);
                close();
              }}
            >
              <Art url={account.avatar_url} className="size-8! rounded-full!" />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-soft">
                  {accountName(account) || t('account')}
                </span>
                <span className="block truncate text-xs text-muted">
                  <AccountStatus account={account} />
                </span>
              </span>
              {account.id === selected && <Icon path={mdiCheck} className="mdi-icon shrink-0" />}
            </button>
          ))}
      </div>
      <div className="shrink-0 border-t border-divider p-3">
        <Link className="text-link" to="/settings#account" onClick={close}>
          {t('accounts_manage')}
        </Link>
      </div>
    </AnchoredPopover>
  );
}
