#version 450

layout(set = 0, binding = 0) uniform Scene {
    vec4 lightDir;
    vec4 lightColor;
    vec4 ambient;
} scene;

layout(location = 0) in vec3 vNormal;
layout(location = 1) in vec3 vColor;
layout(location = 2) in float vEmissive;

layout(location = 0) out vec4 outColor;

void main() {
    vec3 n = normalize(vNormal);
    float diffuse = max(dot(n, -normalize(scene.lightDir.xyz)), 0.0);
    vec3 lit = vColor * (scene.ambient.rgb + diffuse * scene.lightColor.rgb);
    outColor = vec4(mix(lit, vColor * 1.4, vEmissive), 1.0);
}
