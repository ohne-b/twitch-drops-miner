import type { AccountSummary } from '../../app/accounts';

export function accountName(account: AccountSummary) {
  return account.label || account.name || (account.user_id ? String(account.user_id) : '');
}

export function accountStatusKey(account: AccountSummary): string {
  if (account.unavailable) return 'accounts_unavailable';
  if (account.unassigned) return 'accounts_unassigned';
  if (!account.connected) return 'accounts_signed_out';
  if (account.paused) return 'accounts_paused';
  if (['watching', 'awaiting_progress', 'manual_watching'].includes(account.mining))
    return 'accounts_mining';
  if (account.mining === 'discovering') return 'accounts_discovering';
  if (account.mining === 'manual_offline' || account.mining === 'waiting_channel')
    return 'accounts_waiting';
  return 'accounts_idle';
}

export const validAccountLabel = (value: string) =>
  new TextEncoder().encode(value).length <= 100 && !/[\u0000-\u001f\u007f-\u009f]/u.test(value);

// Preserve Twitch's hue, lightening only colors that fail normal-text contrast
// against the darkest-to-lightest surfaces used by the profile controls (#333).
export function readableNameColor(color: string | null): string | undefined {
  if (!color || !/^#[\da-f]{6}$/i.test(color)) return undefined;
  const rgb = [1, 3, 5].map((offset) => parseInt(color.slice(offset, offset + 2), 16));
  const linear = (value: number) => {
    const channel = value / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  };
  for (let step = 0; step <= 100; step++) {
    const adjusted = rgb.map((channel) => Math.round(channel + ((255 - channel) * step) / 100));
    const luminance = adjusted.reduce(
      (total, channel, index) => total + linear(channel) * ([0.2126, 0.7152, 0.0722][index] ?? 0),
      0,
    );
    if ((luminance + 0.05) / (linear(51) + 0.05) >= 4.5)
      return `#${adjusted.map((channel) => channel.toString(16).padStart(2, '0')).join('')}`;
  }
  return undefined;
}
