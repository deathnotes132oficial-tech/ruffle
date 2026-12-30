//! Lifetime tests for the libraries of dynamically loaded movies.

use ruffle_core::Player;
use ruffle_core::backend::audio::SoundHandle;
use ruffle_core::memory_report::MemoryReport;
use ruffle_core::swf::{CharacterId, SoundEvent, SoundInfo};
use ruffle_test_framework::environment::Environment;
use ruffle_test_framework::options::TestOptions;
use ruffle_test_framework::runner::TestStatus;
use ruffle_test_framework::test::Test;
use ruffle_test_framework::vfs::{PhysicalFS, VfsPath};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread::sleep;

/// The movies the player currently holds a library for, by URL.
fn resident_movies(player: &mut Player) -> Vec<String> {
    player.mutate_with_update_context(|context| {
        context
            .library
            .known_movies()
            .map(|movie| movie.url().to_owned())
            .collect()
    })
}

fn resident_children(player: &mut Player) -> Vec<String> {
    resident_movies(player)
        .into_iter()
        .filter(|url| url.ends_with("child.swf"))
        .collect()
}

/// A SWF that has been loaded and unloaded must not leave its library behind.
///
/// Ruffle stores one library per movie in a map that holds the movie strongly,
/// and a library's characters hold that same movie, so no entry ever goes away
/// on its own. Before
/// this was handled, every SWF a movie loaded stayed resident - with all of its
/// characters and decoded bitmaps - for the rest of the session.
///
/// The test movie loads the same child ten times over, unloading each one
/// before the next, so afterwards none of them can be reached from the display
/// list or from ActionScript.
/// How many load/unload cycles `test.swf` performs.
const CYCLES: usize = 10;

pub fn loader_unload_releases_library(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    let test = &Test::from_options(
        TestOptions {
            num_ticks: Some(150),
            output_path: "output.txt".into(),
            ..Default::default()
        },
        VfsPath::new(PhysicalFS::new(
            "tests/swfs/avm2/loader_unload_releases_library/",
        )),
        "loader_unload_releases_library".to_string(),
    )?;

    let mut runner = test.create_test_runner(environment)?;
    loop {
        match runner.tick()? {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let mut player = runner.player().lock().unwrap();
    let children = resident_children(&mut player);

    // The tail of the run is allowed: the last cycle or two may not have been
    // through a collection yet, so a small constant can still be resident. What
    // must not happen is retention that grows with the number of loads, which
    // is what leaves all ten of them here.
    const ALLOWED: usize = 2;
    if children.len() > ALLOWED {
        return Err(format!(
            "{} of the {CYCLES} unloaded child movies are still resident, expected at most \
             {ALLOWED}: {children:?}",
            children.len(),
        )
        .into());
    }

    Ok(())
}

/// Runs `loader_unload_retains_linked_class` and, `frame` frames in, forces
/// a full collection and hands the player to `check`. The run then continues
/// to the end, where the movie's trace output is compared as usual.
///
/// The movie loads a child SWF into a child `ApplicationDomain`, keeps a
/// class from that domain, unloads and drops the content, instantiates the
/// class at frame 90, and releases the class and domain at frame 150.
fn run_linked_class_test(
    environment: &impl Environment,
    frame: u32,
    check: impl FnOnce(&mut Player) -> Result<(), String>,
) -> Result<(), libtest_mimic::Failed> {
    let test = &Test::from_options(
        TestOptions {
            num_ticks: Some(240),
            output_path: "output.txt".into(),
            ..Default::default()
        },
        VfsPath::new(PhysicalFS::new(
            "tests/swfs/avm2/loader_unload_retains_linked_class/",
        )),
        "loader_unload_retains_linked_class".to_string(),
    )?;

    let mut runner = test.create_test_runner(environment)?;
    let mut frames = 0;
    let mut check = Some(check);
    loop {
        let status = runner.tick()?;
        if runner.is_preloaded() {
            frames += 1;
        }
        if frames == frame
            && let Some(check) = check.take()
        {
            let mut player = runner.player().lock().unwrap();
            // Two full cycles: the first may only get as far as dropping a
            // library, whose objects are then swept by the second.
            player.collect_all_garbage();
            player.collect_all_garbage();
            check(&mut player)?;
        }
        match status {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    if check.is_some() {
        return Err(format!("the movie never reached frame {frame}").into());
    }
    Ok(())
}

/// A class taken out of a loaded SWF's `ApplicationDomain` keeps that SWF's
/// library alive after the content has been unloaded and collected - the
/// class can still be instantiated, and instantiating it still finds the
/// characters it is linked to.
///
/// The instantiation itself is checked by the movie's trace output; this
/// checks the library from the outside, after a full collection, at a point
/// where the content is long gone but the class is still held.
pub fn retained_class_keeps_library(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    run_linked_class_test(environment, 60, |player| {
        let children = resident_children(player);
        if children.len() != 1 {
            return Err(format!(
                "expected the child movie to still be resident while its class is held, \
                 found {children:?}"
            ));
        }
        Ok(())
    })
}

/// Once the class and the domain are released as well, nothing needs the
/// loaded SWF any more and its library goes away.
pub fn released_class_frees_library(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    run_linked_class_test(environment, 200, |player| {
        let children = resident_children(player);
        if !children.is_empty() {
            return Err(format!(
                "expected the child movie to be released once its class was, found {children:?}"
            ));
        }
        Ok(())
    })
}

fn resident_child_sounds(player: &mut Player) -> Vec<SoundHandle> {
    player.mutate_with_update_context(|context| {
        let children: Vec<_> = context
            .library
            .known_movies()
            .filter(|movie| movie.url().ends_with("child.swf"))
            .collect();
        children
            .into_iter()
            .filter_map(|movie| context.library.library_for_movie(movie))
            .flat_map(|library| {
                library
                    .characters()
                    .keys()
                    .filter_map(|id| library.get_sound(*id))
                    .collect::<Vec<_>>()
            })
            .collect()
    })
}

/// A released library takes the sounds it registered with the audio backend
/// with it.
pub fn loader_unload_unregisters_sounds(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    let test = &Test::from_options(
        TestOptions {
            num_ticks: Some(150),
            output_path: "output.txt".into(),
            ..Default::default()
        },
        VfsPath::new(PhysicalFS::new(
            "tests/swfs/avm2/loader_unload_releases_sounds/",
        )),
        "loader_unload_releases_sounds".to_string(),
    )?;

    let mut runner = test.create_test_runner(environment)?;
    let mut registered = HashSet::new();
    loop {
        let status = runner.tick()?;
        registered.extend(resident_child_sounds(&mut runner.player().lock().unwrap()));
        match status {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let mut player = runner.player().lock().unwrap();
    player.collect_all_garbage();
    player.collect_all_garbage();
    let resident = resident_child_sounds(&mut player);

    if registered.len() < 10 {
        return Err(format!(
            "expected the ten children to register ten sounds, saw {}",
            registered.len()
        )
        .into());
    }
    let leaked = registered
        .iter()
        .filter(|sound| !resident.contains(sound))
        .filter(|sound| player.audio().get_sound_duration(**sound).is_some())
        .count();
    if leaked > 0 {
        return Err(format!(
            "{leaked} of the {} sounds of released child libraries are still registered",
            registered.len() - resident.len(),
        )
        .into());
    }
    Ok(())
}

const FRAMES_BETWEEN_GC_REQUESTS: usize = 3;
const REQUESTED_GC_WINDOW: usize = 10;

pub fn requested_gc_is_postponed_not_dropped(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    let test = &Test::from_options(
        TestOptions {
            num_ticks: Some(45),
            output_path: "output.txt".into(),
            ..Default::default()
        },
        VfsPath::new(PhysicalFS::new("tests/swfs/avm2/system_gc_cadence/")),
        "system_gc_cadence".to_string(),
    )?;

    let mut runner = test.create_test_runner(environment)?;
    let mut resident = Vec::new();
    loop {
        let status = runner.tick()?;
        let b = resident_movies(&mut runner.player().lock().unwrap())
            .iter()
            .any(|url| url.ends_with("b.swf"));
        resident.push(b);
        match status {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let Some(unloaded) = resident.iter().rposition(|b| *b) else {
        return Err("b.swf was never resident".into());
    };
    let loaded = resident[..unloaded]
        .iter()
        .position(|b| *b)
        .unwrap_or(unloaded);
    if unloaded - loaded > FRAMES_BETWEEN_GC_REQUESTS + REQUESTED_GC_WINDOW + 1 {
        return Err(format!(
            "b.swf stayed resident from frame {loaded} to {unloaded}, past the requested collection's window"
        )
        .into());
    }
    Ok(())
}

const BEEP: CharacterId = 1;

const EVENT_SOUND: SoundInfo = SoundInfo {
    event: SoundEvent::Event,
    in_sample: None,
    out_sample: None,
    num_loops: 1,
    envelope: None,
};

fn sounds_of_released_importers(
    environment: &impl Environment,
    options: TestOptions,
    dir: VfsPath,
) -> Result<(Arc<Mutex<Player>>, Vec<(&'static str, SoundHandle)>), String> {
    let test = &Test::from_options(
        options,
        dir,
        "loader_unload_keeps_imported_sounds".to_string(),
    )
    .map_err(|error| error.to_string())?;
    let mut runner = test
        .create_test_runner(environment)
        .map_err(|error| error.to_string())?;
    loop {
        match runner.tick().map_err(|error| error.to_string())? {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let player = runner.player().clone();
    let mut locked = player.lock().unwrap();
    locked.collect_all_garbage();
    locked.collect_all_garbage();
    let (released, sounds) = locked.mutate_with_update_context(|context| {
        let movies: Vec<_> = context.library.known_movies().collect();
        let resident = |url: &str| movies.iter().find(|movie| movie.url().ends_with(url));
        let released = ["importer.swf", "exporter.swf"]
            .into_iter()
            .all(|url| resident(url).is_none());
        let sounds: Vec<_> = ["asset.swf", "blank.swf"]
            .into_iter()
            .map(|url| {
                let sound = resident(url)
                    .and_then(|movie| context.library.library_for_movie(*movie))
                    .and_then(|library| library.get_sound(BEEP));
                (url, sound)
            })
            .collect();
        (released, sounds)
    });
    drop(locked);

    if !released {
        return Err("the importers' libraries were not released".into());
    }
    let sounds = sounds
        .into_iter()
        .map(|(url, sound)| {
            sound
                .map(|sound| (url, sound))
                .ok_or(format!("{url}'s library has no sound"))
        })
        .collect::<Result<_, _>>()?;
    Ok((player, sounds))
}

fn on_mixer_and_null_audio(
    environment: &impl Environment,
    check: impl Fn(&mut Player, &str, SoundHandle) -> Result<(), String>,
) -> Result<(), libtest_mimic::Failed> {
    let dir = VfsPath::new(PhysicalFS::new(
        "tests/swfs/avm2/loader_unload_keeps_imported_sounds/",
    ));
    let mixer = TestOptions::read_with_subtests(&dir.join("test.toml")?)?.remove(0);
    let null = TestOptions {
        num_ticks: mixer.num_ticks,
        output_path: "output.txt".into(),
        ..Default::default()
    };
    for (backend, options) in [("mixer", mixer), ("null", null)] {
        sounds_of_released_importers(environment, options, dir.clone())
            .and_then(|(player, sounds)| {
                let mut player = player.lock().unwrap();
                sounds
                    .into_iter()
                    .try_for_each(|(url, sound)| check(&mut player, url, sound))
            })
            .map_err(|error| format!("{backend} audio backend: {error}"))?;
    }
    Ok(())
}

pub fn released_importer_keeps_imported_sound(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    on_mixer_and_null_audio(environment, |player, url, sound| {
        player
            .audio_mut()
            .start_sound(sound, &EVENT_SOUND)
            .map(|_| ())
            .map_err(|error| format!("the sound in {url} no longer starts: {error}"))
    })
}

pub fn unregistered_sound_fails_to_start(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    on_mixer_and_null_audio(environment, |player, _, sound| {
        player.audio_mut().unregister_sound(sound);
        match player.audio_mut().start_sound(sound, &EVENT_SOUND) {
            Ok(_) => Err("a sound that is no longer registered started".into()),
            Err(_) => Ok(()),
        }
    })
}

pub fn settled_loads_leave_the_load_manager(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    let dir = VfsPath::new(PhysicalFS::new(
        "tests/swfs/avm2/loader_cancel_in_handlers/",
    ));
    let options = TestOptions::read_with_subtests(&dir.join("test.toml")?)?.remove(0);
    let test = &Test::from_options(options, dir, "loader_cancel_in_handlers".to_string())?;

    let mut runner = test.create_test_runner(environment)?;
    loop {
        match runner.tick()? {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let pending = runner
        .player()
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| MemoryReport::capture(context).pending_loaders);
    if pending > 0 {
        return Err(format!("{pending} settled loads are still registered").into());
    }
    Ok(())
}

fn leaves_nothing_behind(
    environment: &impl Environment,
    name: &str,
) -> Result<(), libtest_mimic::Failed> {
    let dir = VfsPath::new(PhysicalFS::new(format!("tests/swfs/avm2/{name}/")));
    let options = TestOptions::read_with_subtests(&dir.join("test.toml")?)?.remove(0);
    let test = &Test::from_options(options, dir, name.to_string())?;

    let mut runner = test.create_test_runner(environment)?;
    loop {
        match runner.tick()? {
            TestStatus::Continue => {}
            TestStatus::Sleep(duration) => sleep(duration),
            TestStatus::Finished => break,
        }
    }

    let mut player = runner.player().lock().unwrap();
    player.collect_all_garbage();
    player.collect_all_garbage();
    let pending =
        player.mutate_with_update_context(|context| MemoryReport::capture(context).pending_loaders);
    if pending > 0 {
        return Err(format!("{pending} loads of unloaded Loaders are still registered").into());
    }
    let unloaded: Vec<_> = resident_movies(&mut player)
        .into_iter()
        .filter(|url| !url.ends_with("test.swf"))
        .collect();
    if !unloaded.is_empty() {
        return Err(format!("unloaded movies are still resident: {unloaded:?}").into());
    }
    Ok(())
}

pub fn unloading_cancels_loads(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    leaves_nothing_behind(environment, "loader_unload_cancels_loads")
}

pub fn unloading_drops_queued_sounds(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    leaves_nothing_behind(environment, "loader_unload_and_stop_queued_sounds")
}

pub fn unloading_itself_releases_library(
    environment: &impl Environment,
) -> Result<(), libtest_mimic::Failed> {
    leaves_nothing_behind(environment, "loader_unload_and_stop_self")
}
