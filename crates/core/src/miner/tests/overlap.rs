use super::{hybrid::hybrid, *};

#[tokio::test]
async fn saved_only_offline_event_fences_directory_and_manual_results() {
    for manual in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = hybrid(&mut miner, &pool).await;
        let late = miner.channels[0].clone();
        miner.replace_channels(vec![], Instant::now(), &pool);
        miner.event(Event::Offline(20)).await.unwrap();
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert!(miner.watch_source == Source::Streamers);

        tokio::time::pause();
        let requested_at = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::time::resume();
        miner.event(Event::Offline(10)).await.unwrap();
        miner.reselect(&settings).await;
        if manual {
            assert_eq!(
                miner.finish_manual(Ok(Some(late)), requested_at, None),
                None
            );
            assert_eq!(miner.manual.unwrap().channel, 10);
        } else {
            miner.replace_channels(vec![late], requested_at, &pool);
        }
        miner.reselect(&settings).await;
        assert!(miner.watching.is_none(), "manual={manual}");
        pool.close().await;
    }
}

#[tokio::test]
async fn newest_broadcast_evidence_wins_in_both_completion_orders() {
    for directory_first in [true, false] {
        for (saved_newer, broadcast) in [
            (true, None),
            (true, Some("replacement")),
            (true, Some("stream1")),
            (false, None),
            (false, Some("replacement")),
        ] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _, mut pool) = miner(&server).await;
            let settings = hybrid(&mut miner, &pool).await;
            if broadcast.is_some() {
                miner.event(Event::Offline(20)).await.unwrap();
            }
            let mut saved = miner.streamers[1].clone();
            saved.broadcast_id = broadcast.map(str::to_owned);
            let earlier = Instant::now();
            let later = earlier + Duration::from_millis(1);
            miner.refresh_streamers.insert(10, earlier);
            let check = Job::Streamers {
                ids: vec![10],
                requested_at: if saved_newer { later } else { earlier },
                result: Ok(vec![saved]),
            };
            let directory = Job::Channels {
                requested_at: if saved_newer { earlier } else { later },
                result: Ok(miner.channels.clone()),
            };
            let jobs = if directory_first {
                [directory, check]
            } else {
                [check, directory]
            };
            for job in jobs {
                miner.complete(job, &pool).await.unwrap();
                miner.reselect(&settings).await;
            }
            let (id, stream, source) = match (saved_newer, broadcast) {
                (true, None) => (20, "stream2", Source::Streamers),
                (true, Some("replacement")) => (10, "replacement", Source::Streamers),
                _ => (10, "stream1", Source::Drops),
            };
            let current = miner.watch_channel(&settings).unwrap();
            assert_eq!(
                (current.identity.id, current.broadcast_id.as_deref()),
                (id, Some(stream)),
                "directory_first={directory_first} saved_newer={saved_newer} broadcast={broadcast:?}"
            );
            assert!(miner.watch_source == source);
            pool.close().await;
        }
    }
}
