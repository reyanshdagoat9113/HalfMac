/// A damped spring that chases a target value.
/// Used for every animation (island size, later dock zoom) so motion feels "springy" like macOS.
#[derive(Clone, Copy)]
pub struct Spring {
    pub pos: f32,
    vel: f32,
    pub target: f32,
}

impl Spring {
    const STIFFNESS: f32 = 1100.0;
    const DAMPING: f32 = 58.0;

    pub fn new(value: f32) -> Self {
        Self { pos: value, vel: 0.0, target: value }
    }

    /// Advance by `dt` seconds (semi-implicit Euler, fine at 60 fps).
    pub fn step(&mut self, dt: f32) {
        let force = Self::STIFFNESS * (self.target - self.pos) - Self::DAMPING * self.vel;
        self.vel += force * dt;
        self.pos += self.vel * dt;
    }

    pub fn settled(&self) -> bool {
        (self.target - self.pos).abs() < 0.05 && self.vel.abs() < 0.05
    }

    /// Re-express the spring in new units (DPI scale changed).
    pub fn rescale(&mut self, k: f32) {
        self.pos *= k;
        self.vel *= k;
        self.target *= k;
    }

    pub fn snap(&mut self) {
        self.pos = self.target;
        self.vel = 0.0;
    }
}
