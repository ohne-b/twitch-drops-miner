import type { Channel } from '../../shared/lib/types';

export default function ChannelLink({
  channel,
  className = 'font-medium',
}: {
  channel: Pick<Channel, 'login' | 'name'>;
  className?: string;
}) {
  return (
    <a
      className={`${className} hover:underline`}
      href={`https://www.twitch.tv/${encodeURIComponent(channel.login || channel.name)}`}
      target="_blank"
      rel="noreferrer"
    >
      {channel.name}
    </a>
  );
}
