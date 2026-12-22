//! Lightweight native window for SorceryVoice.
mod paint;
use anyhow::{Result, anyhow};
use egui::{Context, ViewportBuilder, ViewportId};
use std::{
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};

pub fn use_gl() -> bool {
    std::env::var("SORCERY_RENDERER").as_deref() == Ok("gl")
}

pub fn run(builder: ViewportBuilder, init: impl FnOnce(&Context) -> Result<Update>) -> Result<()> {
    let events = EventLoop::<Instant>::with_user_event().build()?;
    let proxy = events.create_proxy();
    let ctx = Context::default();
    ctx.set_request_repaint_callback(move |request| {
        if let Some(at) = Instant::now().checked_add(request.delay) {
            let _ = proxy.send_event(at);
        }
    });
    let mut native = Native {
        builder,
        update: init(&ctx)?,
        ctx,
        display: None,
        deadline: None,
        next_frame: Instant::now(),
        error: None,
    };
    events.run_app(&mut native)?;
    native.error.map_or(Ok(()), Err)
}

type Update = Box<dyn FnMut(&Context)>;
struct Native {
    ctx: Context,
    builder: ViewportBuilder,
    update: Update,
    display: Option<Display>,
    deadline: Option<Instant>,
    next_frame: Instant,
    error: Option<anyhow::Error>,
}

struct Display {
    window: Arc<Window>,
    input: egui_winit::State,
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    painter: paint::Painter,
    hidden: bool,
}

impl Display {
    fn new(ctx: &Context, events: &ActiveEventLoop, builder: &ViewportBuilder) -> Result<Self> {
        let window = Arc::new(egui_winit::create_window(ctx, events, builder)?);
        let input = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let backend = softbuffer::Context::new(window.clone()).map_err(|e| anyhow!("{e}"))?;
        let surface =
            softbuffer::Surface::new(&backend, window.clone()).map_err(|e| anyhow!("{e}"))?;
        window.request_redraw();
        Ok(Self {
            window,
            input,
            surface,
            painter: Default::default(),
            hidden: false,
        })
    }

    fn frame(
        &mut self,
        ctx: &Context,
        update: &mut Update,
        events: &ActiveEventLoop,
    ) -> Result<()> {
        let win = &self.window;
        let mut raw = self.input.take_egui_input(win);
        egui_winit::update_viewport_info(
            raw.viewports.entry(ViewportId::ROOT).or_default(),
            ctx,
            win,
            false,
        );
        let output = ctx.run(raw, update);
        self.input
            .handle_platform_output(win, output.platform_output);
        for viewport in output.viewport_output.into_values() {
            for command in &viewport.commands {
                match command {
                    egui::ViewportCommand::Close => events.exit(),
                    egui::ViewportCommand::Visible(v) => self.hidden = !v,
                    _ => {}
                }
            }
            egui_winit::process_viewport_commands(
                ctx,
                &mut Default::default(),
                viewport.commands,
                win,
                &mut Default::default(),
            );
        }
        self.painter.update(&output.textures_delta);
        let size = win.inner_size();
        if let (false, Some(w), Some(h)) = (
            self.hidden,
            NonZeroU32::new(size.width),
            NonZeroU32::new(size.height),
        ) {
            let scale = output.pixels_per_point;
            let jobs = ctx.tessellate(output.shapes, scale);
            self.surface.resize(w, h).map_err(|e| anyhow!("{e}"))?;
            let mut buffer = self.surface.buffer_mut().map_err(|e| anyhow!("{e}"))?;
            self.painter
                .draw(&mut buffer, size.width as usize, scale, &jobs);
            win.pre_present_notify();
            buffer.present().map_err(|e| anyhow!("{e}"))?;
        }
        self.painter.free(output.textures_delta);
        Ok(())
    }
}

impl Native {
    fn redraw(&mut self, events: &ActiveEventLoop) {
        self.deadline = None;
        // Software surfaces have no vsync. Batch cursor events and animation ticks.
        self.next_frame = Instant::now() + Duration::from_millis(16);
        if let Some(display) = &mut self.display {
            if let Err(e) = display.frame(&self.ctx, &mut self.update, events) {
                self.error = Some(e);
                events.exit();
            }
        }
    }
}

impl ApplicationHandler<Instant> for Native {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.display.is_none() {
            match Display::new(&self.ctx, events, &self.builder) {
                Ok(d) => self.display = Some(d),
                Err(e) => {
                    self.error = Some(e);
                    events.exit();
                }
            }
        }
    }
    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(d) = &mut self.display else { return };
        let response = d.input.on_window_event(&d.window, &event);
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => events.exit(),
            WindowEvent::RedrawRequested => self.redraw(events),
            WindowEvent::CursorMoved { .. } if response.repaint && !d.hidden => {
                self.deadline = Some(Instant::now());
            }
            _ if response.repaint && !d.hidden => d.window.request_redraw(),
            _ => {}
        }
    }
    fn user_event(&mut self, _: &ActiveEventLoop, at: Instant) {
        self.deadline = Some(self.deadline.map_or(at, |old| old.min(at)));
    }
    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        events.set_control_flow(ControlFlow::Wait);
        if let Some(at) = self.deadline {
            let at = at.max(self.next_frame);
            if at > Instant::now() {
                events.set_control_flow(ControlFlow::WaitUntil(at));
            } else if let Some(d) = &self.display {
                self.deadline = None;
                // Hidden windows may never receive RedrawRequested. Drain tray commands directly.
                if d.hidden {
                    self.redraw(events);
                } else {
                    d.window.request_redraw();
                }
            }
        }
    }
}
