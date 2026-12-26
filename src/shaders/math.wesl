fn glsl_mod(value: f32, modulus: f32) -> f32 {
    return value - modulus * floor(value / modulus);
}
