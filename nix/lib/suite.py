# The assertions, once for every backend.
#
# Runs with `player` bound to the machine, `server` to the backend adapter, `FIXTURE` to
# what the media library is known to contain and `PATHS` to where it sits. Anything that
# has to know how a particular server is asked a question lives behind `server`;
# everything here is written in terms of what a person would say happened.
#
# The subtests split two ways. The ones about the player - that the unit comes up, that
# mpv gets the arguments it was configured with, that a controller can pause - hold
# whatever shelfmpv is browsing, and run everywhere. The ones that ask a server what it
# thinks happened run only where the server is a real one, because a stub agrees with
# whatever it is sent and so can never disagree with a mistake.

server.boot()
if server.real:
    server.prepare()

# Signed in to once and kept, so that shelfmpv can be started again with a setting changed
# and still be the player the server knows.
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

    # The module writes mpvArgs out as --mpv-arg=--vo=null: a hyphen-leading value
    # attached with an equals sign, which is the shape most likely to be mangled between
    # the unit file, shelfmpv's own parsing and mpv. Read it back off the process rather
    # than trusting that it survived the trip.
    launched = mpv_cmdline(player)
    for argument in ["--vo=null", "--ao=null", "--no-config"]:
        assert argument in launched, f"mpv never got {argument}: {launched}"

with subtest("a film is handed to mpv on its own"):
    # Nothing follows a film, and the queue the other cases check for is built only where
    # something does. A film that arrived with a season behind it would mean the wrong
    # thing had been asked for.
    playlist = mpv_playlist(player)
    assert len(playlist) == 1, playlist

if server.real:
    with subtest("the server records the progress shelfmpv reports"):
        # The point of a real server: a stub accepts any progress report and a real one
        # rejects a malformed one, so if the request were wrong this would stay absent.
        assert server.await_progress(film), "the server recorded no progress at all"

with subtest("a controller can pause and resume"):
    server.pause()
    # Longer than any server's heartbeat: mpv says nothing while paused, and a server
    # that hears nothing for long enough takes the play to be over.
    player.sleep(12)
    server.resume()

if server.real:
    with subtest("a controller's seek lands where it was sent"):
        server.seek(200_000)
        _ = await_mpv_position(player, 200)

with subtest("stopping puts mpv away"):
    server.stop()

if server.real:
    with subtest("the server resumes from where the play was stopped"):
        # Not merely that some progress arrived, which the first report would show, but
        # that the last one said where playback really was.
        position = server.await_position(film, 200_000)
        assert position is not None and abs(position - 200_000) <= 10_000, (
            f"the server would resume at {position}ms, not about 200000ms"
        )

reports = server.reports()
if reports is not None:
    with subtest("every state the player passed through was reported"):
        # Only worth asserting where the reports themselves were kept. A real server shows
        # that progress arrived but not that a stop did, because a stop leaves the same
        # mark as the progress before it.
        states = [report.get("state") for report in reports]
        for expected in ["playing", "paused", "stopped"]:
            assert expected in states, f"{expected} was never reported: {states}"

    with subtest("a paused play is still reported on the heartbeat"):
        assert states.count("paused") >= 2, (
            f"a pause was reported only as it began: {states}"
        )

if server.real:
    with subtest("an episode queues what its server means by it"):
        # What a controller asking for one episode means is the server's to say. On
        # Plex it is the whole show, and the regression this exists for is there:
        # asking a server to queue the episode itself is answered with a queue starting
        # at that episode, which is a correct answer to a question nobody meant to ask.
        # The list has to be named and the item within it, and the only way to see which
        # was asked is to count what came back. A Jellyfin controller means "this one
        # onward" and sends that list itself, and then the player's part is keeping to it.
        show = FIXTURE["show"]
        count, before = server.episode_queue()
        episode = server.episode(
            show["title"], show["playing"]["season"], show["playing"]["episode"]
        )
        server.play(episode)

        # A queue the server agrees with is no use if it never reached the player, and
        # the entries before the playing one are inserted rather than appended - a
        # different path through the code from the ones after it. Looked at first,
        # because asking the server may end the play.
        await_mpv_playlist(player, count, before)

        queue = server.await_queue("video", episode)
        assert len(queue) == count, f"expected {count} episodes, got {queue}"
        assert queue.index(episode) == before, (
            f"the playing episode sits at {queue.index(episode)} of {len(queue)}, "
            f"where {before} were meant to be before it"
        )
        server.stop()

    with subtest("a track queues its album, not itself"):
        # The same mistake is louder here: a server asked to queue one track answers with
        # a queue of that one track, so an album picked up this way plays and stops.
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
        # Each server decides for itself from the report that ends a play, so this is
        # the one place a position reported slightly wrong at the end shows.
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
        # The first file mpv is started on and the ones it is handed later are handed
        # their subtitles two different ways, and each way has failed on its own: one by
        # leaving the first file's subtitle on every file after it, the other by never
        # reaching mpv at all. The episode with none between two with one is what shows
        # the first; the second with a subtitle, the other.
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
        # Added last and then next, so the one added second has to be put in front of
        # the one added first rather than simply after it.
        later = server.episode(FIXTURE["show"]["title"], 1, 2)
        sooner = server.episode(FIXTURE["show"]["title"], 1, 1)
        server.play(film)
        server.add(later, next=False)
        server.add(sooner, next=True)
        await_mpv_playlist(player, 3, 0)

        # Waited for in that order rather than counted: a server that queues the rest of
        # the season behind an episode has filled the playlist past any count after the
        # first add alone, before the second has reached mpv.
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
        # The first of mpv's audio tracks, which is the English one.
        mpv_set(player, "aid", 1)
        server.await_chosen(chooser, "audio", ids[english])
        server.stop()

    if server.converts:
        with subtest("a ceiling under a file's rate plays a conversion of it"):
            # Stopped and started again rather than restarted, so that the server has let
            # go of the player it had before a command is sent to the one it has now.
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
            # A conversion is cut into pieces and mpv lands on the start of one unless
            # told better, which puts it seconds short of where it was sent.
            server.seek(60_000)
            _ = await_mpv_position(player, 60, slack=2)

        with subtest("other tracks in a conversion are a new conversion in its place"):
            # A conversion holds only the tracks it was made with, so another pick is
            # another conversion - swapped in where the old one was, from where the old
            # one had got.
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
                # Numbered as in the file, the one track a conversion holds is not picked,
                # and it plays in silence.
                assert mpv_chosen(player, "audio"), f"{path} plays with no sound"
                after = mpv_position(player) or 0
                assert after >= before - 5, f"it went back to {after}s from {before}s"
            assert mpv_chosen(player, "sub") is None, "a subtitle is still shown"
            server.stop()
