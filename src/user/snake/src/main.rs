//! SnakeOS user-space game. No kernel callbacks or hardware addresses.
#![no_std]
#![no_main]
mod score;
mod view;
use score::Score;
use snake_game::{Direction, Game, Phase};
use snake_user_libc::{self as sys, types::*, Errno};
use snake_user_libgfx::{Display, FrameClock, Input, Surface};

sys::entry!(main);

fn log(msg: &[u8]) {
    let _ = sys::write(1, msg);
}

fn play() -> Result<(), Errno> {
    let mut surface = Surface::new(view::W, view::H)?;
    let mut scene = surface.canvas();
    let screen = Display::open()?;
    let info = screen.info();
    if info.width < view::W || info.height < view::H {
        return Err(sys::errno::ENOTSUP);
    }
    let x = (info.width - view::W) / 2;
    let y = (info.height - view::H) / 2;
    let input = Input::open()?;
    let mut score = Score::open();
    let mut game = Game::new(sys::time_ms(CLOCK_MONOTONIC)? as u32);
    let mut clock = FrameClock::new(30)?;
    let mut elapsed = 0;
    let mut pulse = 0;
    let mut fps = 0;
    let mut ctrl = 0;
    let mut dirty = true;
    loop {
        if dirty {
            view::draw(&mut scene, &game, &score, fps);
            screen.present(&scene, x, y)?;
            dirty = false;
            match game.phase() {
                Phase::Ready => {
                    if score.best > 0 {
                        log(b"snake: best restored\n");
                    }
                    log(if score.label() == "DISK" {
                        b"snake: ready disk\n"
                    } else {
                        b"snake: ready ram\n"
                    });
                }
                Phase::Paused => log(b"snake: paused\n"),
                Phase::Lost | Phase::Won => log(b"snake: round over\n"),
                Phase::Moving => {}
            }
        }
        let moving = game.phase() == Phase::Moving;
        let timeout = if moving { clock.timeout_ms()? } else { -1 };
        if let Some(ev) = input.wait(timeout)? {
            if ev.kind == EV_KEY {
                let mask = match ev.code {
                    KEY_LEFT_CTRL => 1,
                    KEY_RIGHT_CTRL => 2,
                    _ => 0,
                };
                if ev.value == 0 {
                    ctrl &= !mask;
                } else {
                    ctrl |= mask;
                    match ev.code {
                        KEY_ESC | KEY_Q => break,
                        KEY_C if ctrl != 0 => break,
                        KEY_LEFT | KEY_A => game.steer(Direction::Left),
                        KEY_RIGHT | KEY_D => game.steer(Direction::Right),
                        KEY_UP | KEY_W => game.steer(Direction::Up),
                        KEY_DOWN | KEY_S => game.steer(Direction::Down),
                        KEY_SPACE | KEY_ENTER => game.toggle(),
                        _ => {}
                    }
                }
            } else if ev.kind == EV_BUTTON && ev.code == BTN_LEFT && ev.value != 0 {
                game.toggle();
            }
        }
        if moving != (game.phase() == Phase::Moving) {
            if !moving {
                clock = FrameClock::new(30)?;
                elapsed = 0;
                fps = 0;
                log(b"snake: playing\n");
            }
            dirty = true;
            continue;
        }
        if !moving {
            continue;
        }
        let Some(frame) = clock.tick()? else { continue };
        fps = frame.fps;
        // Bound catch-up to one cell even after a slow disk or VM pause.
        elapsed += frame.elapsed_ms.min(game.period_ms());
        if elapsed >= game.period_ms() {
            elapsed -= game.period_ms();
            let previous = game.score();
            game.step();
            if game.score() > previous {
                let record = game.score() > score.best;
                score.update(game.score());
                if score.failed {
                    log(b"snake: save failed\n");
                } else if record {
                    log(b"snake: new best\n");
                }
                log(b"snake: fruit\n");
            }
            dirty = true;
        } else {
            pulse = (pulse + 1) % 30;
            let rect = view::fruit(&mut scene, game.food(), pulse);
            screen.present_region(&scene, rect, x + rect.x, y + rect.y)?;
        }
    }
    if score.failed {
        score.update(game.score());
    }
    if score.failed {
        return Err(sys::errno::EIO);
    }
    Ok(())
}

extern "C" fn main(_: *const u8) -> ! {
    match play() {
        Ok(()) => {
            log(b"snake: bye\n");
            sys::exit(0)
        }
        Err(e) => {
            let _ = sys::write(2, sys::errno::errno_name(e).as_bytes());
            log(b"\n");
            sys::exit(1)
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    log(b"snake: panic\n");
    sys::exit(101)
}
