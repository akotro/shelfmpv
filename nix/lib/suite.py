# The assertions, once for every backend.
#
# Runs with `player` bound to the machine, `server` to the backend adapter, `FIXTURE` to
# what the media library is known to contain and `PATHS` to where it sits. Anything that
# has to know how a particular server is asked a question lives behind `server`;
# everything here is written in terms of what a person would say happened.
#
# The subtests split two ways. The ones about the player - that the unit comes up, that
# mpv gets the arguments it was configured with, that a controller can pause - hold
# whatever plexmpv is browsing, and run everywhere. The ones that ask a server what it
# thinks happened run only where the server is a real one, because a stub agrees with
# whatever it is sent and so can never disagree with a mistake.

server.boot()
if server.real:
    server.prepare()

with subtest("the service starts and listens for controllers"):
    write_config(player, server.config())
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
    # the unit file, plexmpv's own parsing and mpv. Read it back off the process rather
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
    with subtest("the server records the progress plexmpv reports"):
        # The point of a real server: a stub accepts any progress report and a real one
        # rejects a malformed one, so if the request were wrong this would stay absent.
        assert server.await_progress(film), "the server recorded no progress at all"

with subtest("a controller can pause and resume"):
    server.pause()
    # Longer than any server's heartbeat: mpv says nothing while paused, and a server
    # that hears nothing for long enough takes the play to be over.
    player.sleep(12)
    server.resume()

with subtest("stopping puts mpv away"):
    server.stop()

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
