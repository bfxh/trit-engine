//! Small `f64` vector/quaternion helpers used by the physics solver.
//!
//! All public physics coordinates are metres (`[f64; 3]`), masses kilograms
//! and time seconds. Keeping the math local keeps the crate dependency-free
//! and deterministic across platforms.

pub type Vec3 = [f64; 3];

#[inline]
pub(crate) fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(crate) fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn scale(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn neg(a: Vec3) -> Vec3 {
    [-a[0], -a[1], -a[2]]
}

#[inline]
pub(crate) fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn length_sq(a: Vec3) -> f64 {
    dot(a, a)
}

#[inline]
pub(crate) fn length(a: Vec3) -> f64 {
    length_sq(a).sqrt()
}

#[inline]
pub(crate) fn normalize_or(a: Vec3, fallback: Vec3) -> Vec3 {
    let len = length(a);
    if len > 1.0e-12 && len.is_finite() {
        scale(a, 1.0 / len)
    } else {
        fallback
    }
}

#[inline]
pub(crate) fn lerp(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn is_finite3(a: Vec3) -> bool {
    a[0].is_finite() && a[1].is_finite() && a[2].is_finite()
}

/// Unit quaternion `[x, y, z, w]` describing a rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    /// Identity rotation.
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Rotation of `angle` radians around `axis` (normalised internally).
    pub fn from_axis_angle(axis: Vec3, angle: f64) -> Self {
        let axis = normalize_or(axis, [0.0, 1.0, 0.0]);
        let half = angle * 0.5;
        let s = half.sin();
        Self {
            x: axis[0] * s,
            y: axis[1] * s,
            z: axis[2] * s,
            w: half.cos(),
        }
        .normalized()
    }

    /// Rotation `roll` around X, then `pitch` around Y, then `yaw` around Z
    /// (radians, `q = qz * qy * qx`).
    pub fn from_euler_xyz(roll: f64, pitch: f64, yaw: f64) -> Self {
        Self::from_axis_angle([0.0, 0.0, 1.0], yaw)
            .compose(Self::from_axis_angle([0.0, 1.0, 0.0], pitch))
            .compose(Self::from_axis_angle([1.0, 0.0, 0.0], roll))
            .normalized()
    }

    /// Normalises the quaternion; non-finite or zero quaternions fall back to
    /// the identity rotation.
    pub fn normalized(self) -> Self {
        let len_sq = self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w;
        if !len_sq.is_finite() || len_sq < 1.0e-18 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / len_sq.sqrt();
        Self {
            x: self.x * inv,
            y: self.y * inv,
            z: self.z * inv,
            w: self.w * inv,
        }
    }

    /// Hamilton product `self * rhs` (apply `rhs` first, then `self`).
    pub fn compose(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
    }

    /// Conjugate (inverse for unit quaternions).
    pub fn conjugate(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
            z: -self.z,
            w: self.w,
        }
    }

    /// Rotates `v` by this unit quaternion.
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let q = Self {
            x: v[0],
            y: v[1],
            z: v[2],
            w: 0.0,
        };
        let r = self.compose(q).compose(self.conjugate());
        [r.x, r.y, r.z]
    }

    /// Exact rotation integration for constant world angular velocity over
    /// `dt`: `q' = exp(0.5 * omega * dt) * q`, normalised.
    pub(crate) fn integrate(self, omega: Vec3, dt: f64) -> Self {
        let angle = length(omega) * dt;
        if !angle.is_finite() || angle < 1.0e-12 {
            return self.normalized();
        }
        Self::from_axis_angle(omega, angle)
            .compose(self)
            .normalized()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quaternion_rotates_and_integrates() {
        let q = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
        let v = q.rotate([1.0, 0.0, 0.0]);
        assert!((v[0]).abs() < 1e-9 && (v[1] - 1.0).abs() < 1e-9);
        let spun = Quat::IDENTITY.integrate([0.0, 0.0, 2.0], 0.5);
        let w = spun.rotate([1.0, 0.0, 0.0]);
        assert!((w[0] - 1.0_f64.cos()).abs() < 1e-9, "w={w:?}");
        assert!((w[1] - 1.0_f64.sin()).abs() < 1e-9, "w={w:?}");
        assert_eq!(
            Quat::normalized(Quat {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 0.0
            }),
            Quat::IDENTITY
        );
    }
}
