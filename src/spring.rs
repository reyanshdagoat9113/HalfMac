/// A damped spring that chases a target value.
/// Used for every animation (island size, later dock zoom) so motion feels "springy" like macOS.
#[derive(Clone, Copy)]
pub struct Spring {
    pub pos: f32,
    vel: f32,
    pub target: f32,
}

impl Spring {
    pub fn new(value: f32) -> Self {
        Self { pos: value, vel: 0.0, target: value }
    }

    /// Same, with your own stiffness and damping (the island's speed setting).
    pub fn step_with(&mut self, dt: f32, stiffness: f32, damping: f32) {
        let force = stiffness * (self.target - self.pos) - damping * self.vel;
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
