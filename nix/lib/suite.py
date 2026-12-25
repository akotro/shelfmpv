server.boot()
if server.real:
    server.prepare()

settings = server.config()

with subtest("the service starts and listens for controllers"):
    write_config(player, settings)
    start_player(player)
    server.await_castable()

with subtest("the firewall lets a controller in"):
    rules = player.succeed("nft list ruleset")
    assert "32500" in rules, "the cast port was not opened"
    assert "32412" in rules, "the discovery port was not opened"

with subtest("a controller can play a film"):
    film = server.film(FIXTURE["movie"]["title"])
    server.play(film)

    launched = mpv_cmdline(player)
    assert not any(
        marker in launched for marker in ("--http-header-fields", "http://", "https://")
    ), "mpv received a URL or HTTP headers on its command line"
    for argument in ["--vo=null", "--ao=null", "--no-config"]:
        assert argument in launched, f"mpv never got {argument}: {launched}"

with subtest("a film is handed to mpv on its own"):
    playlist = await_mpv_playlist(player, 1, 0)
    assert len(playlist) == 1, playlist

if server.real:
    with subtest("the server records the progress shelfmpv reports"):
        assert server.await_progress(film), "the server recorded no progress at all"

with subtest("a controller can pause and resume, and markers are chapters"):
    server.pause()
    # Longer than any server's heartbeat: a server that hears nothing from mpv for
    # long enough takes the play to be over.
    player.sleep(12)
    if not server.real:
        # Asked while paused, as the film is over in half a minute.
        chapters = [
            {"title": "Intro", "time": 2.5},
            {"title": "End Intro", "time": 9.0},
            {"title": "Credits", "time": 25.0},
        ]
        await_mpv_state(
            player, "chapter-list", lambda value: value == chapters, str(chapters)
        )
    server.resume()

if server.real:
    with subtest("a controller's seek lands where it was sent"):
        server.seek(200_000)
        _ = await_mpv_position(player, 200)

with subtest("stopping puts mpv away"):
    server.stop()

if server.real:
    with subtest("the server resumes from where the play was stopped"):
        position = server.await_position(film, 200_000)
        assert position is not None and abs(position - 200_000) <= 10_000, (
            f"the server would resume at {position}ms, not about 200000ms"
        )

reports = server.reports()
if reports is not None:
    with subtest("every state the player passed through was reported"):
        # A real server would show that progress arrived but not that a stop did: a
        # stop leaves the same mark as the progress before it.
        states = [report.get("state") for report in reports]
        for expected in ["playing", "paused", "stopped"]:
            assert expected in states, f"{expected} was never reported: {states}"

    with subtest("a paused play is still reported on the heartbeat"):
        assert states.count("paused") >= 2, (
            f"a pause was reported only as it began: {states}"
        )

if server.real:
    with subtest("an episode queues what its server means by it"):
        show = FIXTURE["show"]
        count, before = server.episode_queue()
        episode = server.episode(
            show["title"], show["playing"]["season"], show["playing"]["episode"]
        )
        server.play(episode)

        # Before asking the server, which may end the play.
        await_mpv_playlist(player, count, before)

        queue = server.await_queue("video", episode)
        assert len(queue) == count, f"expected {count} episodes, got {queue}"
        assert queue.index(episode) == before, (
            f"the playing episode sits at {queue.index(episode)} of {len(queue)}, "
            f"where {before} were meant to be before it"
        )
        server.stop()

    with subtest("a track queues its album, not itself"):
        album = FIXTURE["album"]
        track = server.track(album["artist"], album["title"], album["playing"])
        server.play(track)

        await_mpv_playlist(player, album["total"], album["before"])

        queue = server.await_queue("music", track)
        assert len(queue) == album["total"], f"expected the whole album, got {queue}"
        assert queue.index(track) == album["before"], (
            f"the playing track sits at {queue.index(track)} of {len(queue)}"
        )
        server.stop()

if server.real:
    with subtest("a film asked for part way in starts there"):
        server.play(film, offset_ms=330_000)
        _ = await_mpv_position(player, 330, slack=10)

    with subtest("a film played to its end is counted as watched"):
        await_no_mpv(player)
        assert server.await_played(film), "the server never counted the film as watched"

if server.real:
    show = FIXTURE["show"]
    walk = [
        (
            server.episode(show["title"], step["season"], step["episode"]),
            step["subtitled"],
        )
        for step in show["walk"]
    ]
    server.prefer_subtitles([episode for episode, subtitled in walk if subtitled])

    with subtest("each episode in a queue shows its own subtitle file and no other"):
        server.play(walk[0][0])
        path: str | None = None
        seen: list[str] = []
        for episode, subtitled in walk:
            if path is not None:
                server.next()
            path = await_mpv_file(player, path)
            server.await_now_playing(episode)
            files = [
                track for track in mpv_tracks(player, "sub") if track.get("external")
            ]
            if not subtitled:
                assert not files, f"{path} was handed another file's subtitle: {files}"
                continue
            assert len(files) == 1, f"{path} was not handed its one subtitle: {files}"
            assert files[0].get("selected"), f"{path}'s subtitle is not shown: {files}"
            name = files[0].get("external-filename", "")
            assert name not in seen, f"{path} was handed a subtitle seen before: {name}"
            seen.append(name)

    with subtest("a controller can go back through the queue"):
        server.previous()
        _ = await_mpv_file(player, path)
        server.await_now_playing(walk[1][0])
        server.stop()

if server.real and server.adds:
    with subtest("a controller can add to what is playing"):
        later = server.episode(FIXTURE["show"]["title"], 1, 2)
        sooner = server.episode(FIXTURE["show"]["title"], 1, 1)
        server.play(film)
        server.add(later, next=False)
        server.add(sooner, next=True)
        await_mpv_playlist(player, 3, 0)

        # In that order rather than by count: a server that queues the season behind an
        # episode fills the playlist past any count after the first add alone.
        def in_order(value: object) -> bool:
            names = [entry["filename"] for entry in cast(list[Entry], value or [])]
            return len(names) >= 3 and sooner in names[1] and later in names[2]

        await_mpv_state(player, "playlist", in_order, f"{sooner} then {later}")
        server.stop()

if server.real:
    tracks = FIXTURE["tracks"]
    english, french = tracks["audio"]
    english_subtitles, french_subtitles = tracks["subtitles"]
    chooser = server.film(tracks["title"])
    ids = {
        title: server.stream(chooser, kind, title)
        for kind, titles in [
            ("audio", tracks["audio"]),
            ("subtitle", tracks["subtitles"]),
        ]
        for title in titles
    }

    with subtest("a controller's pick of tracks is played"):
        server.play(chooser)
        path = await_mpv_file(player)
        assert ".m3u8" not in path, f"a file this player can play was converted: {path}"
        await_mpv_chosen(player, "audio", english)
        server.send_streams(audio=ids[french])
        await_mpv_chosen(player, "audio", french)
        server.send_streams(subtitle=ids[french_subtitles])
        await_mpv_chosen(player, "sub", french_subtitles)
        server.send_streams(subtitle=OFF)
        await_mpv_chosen(player, "sub", None)

    with subtest("a pick made in mpv is told to the server"):
        mpv_set(player, "aid", 1)
        server.await_chosen(chooser, "audio", ids[english])
        server.stop()

    if server.converts:
        with subtest("a ceiling under a file's rate plays a conversion of it"):
            # Stopped first, so the server lets go of the player it had before a
            # command reaches the one it has now.
            start_player(player, "stop")
            server.await_uncastable()
            write_config(player, {**settings, "quality": "720 kbps"})
            start_player(player)
            server.await_castable()
            server.play(chooser)
            path = await_mpv_file(player)
            assert ".m3u8" in path, (
                f"a file over the ceiling was played as it is: {path}"
            )

        with subtest("a seek in a conversion lands where it was sent"):
            # A conversion is cut into pieces and mpv lands on the start of one,
            # seconds short of where it was sent.
            server.seek(60_000)
            _ = await_mpv_position(player, 60, slack=2)

        with subtest("other tracks in a conversion are a new conversion in its place"):
            for audio, subtitle in [
                (ids[french], None),
                (None, ids[french_subtitles]),
                (None, OFF),
            ]:
                before = mpv_position(player) or 0
                server.send_streams(audio=audio, subtitle=subtitle)
                path = await_mpv_file(player, path)
                playlist = mpv_playlist(player)
                assert len(playlist) == 1, (
                    f"the old conversion was left behind: {playlist}"
                )
                # Numbered as in the file, the one track a conversion holds would not
                # be picked, and it plays in silence.
                assert mpv_chosen(player, "audio"), f"{path} plays with no sound"
                after = mpv_position(player) or 0
                assert after >= before - 5, f"it went back to {after}s from {before}s"
            assert mpv_chosen(player, "sub") is None, "a subtitle is still shown"
            server.stop()
