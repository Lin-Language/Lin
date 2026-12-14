// vkshim: a thin, flat C API over Vulkan + SDL3's Vulkan helpers, so the game in Lin only deals in
// ints, floats and pointers. The shim owns all the Vulkan struct plumbing; the game decides what to
// draw. The scene is always rendered into an offscreen colour+depth target and copied to a host
// buffer (so headless runs can read pixels back). If an SDL window with a Vulkan surface is
// available, the offscreen image is also blitted to its swapchain and presented.
//
// Vertex layout (10 floats): position(3) normal(3) colour(3) emissive(1).
#include <SDL3/SDL.h>
#include <SDL3/SDL_vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

#define MAX_MESHES 32
#define VERTEX_FLOATS 10
#define COLOR_FORMAT VK_FORMAT_R8G8B8A8_UNORM
#define DEPTH_FORMAT VK_FORMAT_D32_SFLOAT

typedef struct {
    VkBuffer buffer;
    VkDeviceMemory memory;
    uint32_t vertexCount;
} Mesh;

typedef struct {
    int width, height;
    VkInstance instance;
    VkPhysicalDevice phys;
    VkDevice device;
    uint32_t queueFamily;
    VkQueue queue;
    char deviceName[256];
    VkPhysicalDeviceMemoryProperties memProps;

    VkImage colorImage, depthImage;
    VkDeviceMemory colorMem, depthMem;
    VkImageView colorView, depthView;
    VkRenderPass renderPass;
    VkFramebuffer framebuffer;

    VkBuffer readback;
    VkDeviceMemory readbackMem;
    uint8_t *pixels;

    VkBuffer sceneBuf;
    VkDeviceMemory sceneMem;
    float *sceneMapped;
    VkDescriptorSetLayout setLayout;
    VkDescriptorPool descPool;
    VkDescriptorSet descSet;
    VkPipelineLayout pipeLayout;
    VkPipeline pipeline;

    VkCommandPool cmdPool;
    VkCommandBuffer cmd;
    VkFence fence;

    Mesh meshes[MAX_MESHES];
    int meshCount;

    SDL_Window *window;
    VkSurfaceKHR surface;
    VkSwapchainKHR swapchain;
    VkImage *swapImages;
    uint32_t swapCount;
    uint32_t swapIndex;
    VkExtent2D swapExtent;
    VkSemaphore acquireSem, renderSem;
    int swapActive;
} Ctx;

static int fail(const char *what, VkResult r) {
    fprintf(stderr, "vkshim: %s failed (%d)\n", what, (int)r);
    return 0;
}
#define CHECK(call) do { VkResult r_ = (call); if (r_ != VK_SUCCESS) return fail(#call, r_); } while (0)

static uint32_t find_memory(Ctx *c, uint32_t typeBits, VkMemoryPropertyFlags want) {
    for (uint32_t i = 0; i < c->memProps.memoryTypeCount; i++) {
        if ((typeBits & (1u << i)) && (c->memProps.memoryTypes[i].propertyFlags & want) == want) return i;
    }
    return UINT32_MAX;
}

static int make_buffer(Ctx *c, VkDeviceSize size, VkBufferUsageFlags usage, VkMemoryPropertyFlags props,
                       VkBuffer *buf, VkDeviceMemory *mem) {
    VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bi.size = size;
    bi.usage = usage;
    bi.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    CHECK(vkCreateBuffer(c->device, &bi, NULL, buf));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(c->device, *buf, &req);
    VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    ai.allocationSize = req.size;
    ai.memoryTypeIndex = find_memory(c, req.memoryTypeBits, props);
    if (ai.memoryTypeIndex == UINT32_MAX) return fail("find_memory(buffer)", VK_ERROR_UNKNOWN);
    CHECK(vkAllocateMemory(c->device, &ai, NULL, mem));
    CHECK(vkBindBufferMemory(c->device, *buf, *mem, 0));
    return 1;
}

static int make_image(Ctx *c, VkFormat fmt, VkImageUsageFlags usage, VkImageAspectFlags aspect,
                      VkImage *img, VkDeviceMemory *mem, VkImageView *view) {
    VkImageCreateInfo ii = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ii.imageType = VK_IMAGE_TYPE_2D;
    ii.format = fmt;
    ii.extent = (VkExtent3D){(uint32_t)c->width, (uint32_t)c->height, 1};
    ii.mipLevels = 1;
    ii.arrayLayers = 1;
    ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_OPTIMAL;
    ii.usage = usage;
    ii.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    CHECK(vkCreateImage(c->device, &ii, NULL, img));
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(c->device, *img, &req);
    VkMemoryAllocateInfo ai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    ai.allocationSize = req.size;
    ai.memoryTypeIndex = find_memory(c, req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (ai.memoryTypeIndex == UINT32_MAX) return fail("find_memory(image)", VK_ERROR_UNKNOWN);
    CHECK(vkAllocateMemory(c->device, &ai, NULL, mem));
    CHECK(vkBindImageMemory(c->device, *img, *mem, 0));
    VkImageViewCreateInfo vi = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    vi.image = *img;
    vi.viewType = VK_IMAGE_VIEW_TYPE_2D;
    vi.format = fmt;
    vi.subresourceRange = (VkImageSubresourceRange){aspect, 0, 1, 0, 1};
    CHECK(vkCreateImageView(c->device, &vi, NULL, view));
    return 1;
}

static VkShaderModule load_shader(Ctx *c, const char *dir, const char *name) {
    char path[1024];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    FILE *f = fopen(path, "rb");
    if (!f) {
        fprintf(stderr, "vkshim: cannot open shader %s\n", path);
        return VK_NULL_HANDLE;
    }
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    uint32_t *code = malloc((size_t)n);
    size_t got = fread(code, 1, (size_t)n, f);
    fclose(f);
    if ((long)got != n) {
        free(code);
        return VK_NULL_HANDLE;
    }
    VkShaderModuleCreateInfo si = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
    si.codeSize = (size_t)n;
    si.pCode = code;
    VkShaderModule m = VK_NULL_HANDLE;
    vkCreateShaderModule(c->device, &si, NULL, &m);
    free(code);
    return m;
}

static int create_instance(Ctx *c, int withWindow) {
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "lin-vulkan-game";
    app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo ii = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ii.pApplicationInfo = &app;
    if (withWindow) {
        Uint32 n = 0;
        const char *const *exts = SDL_Vulkan_GetInstanceExtensions(&n);
        if (!exts) return 0;
        ii.enabledExtensionCount = n;
        ii.ppEnabledExtensionNames = exts;
    }
    return vkCreateInstance(&ii, NULL, &c->instance) == VK_SUCCESS;
}

static int pick_device(Ctx *c) {
    uint32_t n = 0;
    vkEnumeratePhysicalDevices(c->instance, &n, NULL);
    if (n == 0) return 0;
    VkPhysicalDevice *devs = malloc(n * sizeof *devs);
    vkEnumeratePhysicalDevices(c->instance, &n, devs);
    int found = 0;
    for (uint32_t d = 0; d < n && !found; d++) {
        uint32_t qn = 0;
        vkGetPhysicalDeviceQueueFamilyProperties(devs[d], &qn, NULL);
        VkQueueFamilyProperties *qs = malloc(qn * sizeof *qs);
        vkGetPhysicalDeviceQueueFamilyProperties(devs[d], &qn, qs);
        for (uint32_t q = 0; q < qn && !found; q++) {
            if (!(qs[q].queueFlags & VK_QUEUE_GRAPHICS_BIT)) continue;
            if (c->surface != VK_NULL_HANDLE) {
                VkBool32 ok = VK_FALSE;
                vkGetPhysicalDeviceSurfaceSupportKHR(devs[d], q, c->surface, &ok);
                if (!ok) continue;
            }
            c->phys = devs[d];
            c->queueFamily = q;
            found = 1;
        }
        free(qs);
    }
    free(devs);
    return found;
}

static int create_swapchain(Ctx *c) {
    VkSurfaceCapabilitiesKHR caps;
    CHECK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(c->phys, c->surface, &caps));
    if (!(caps.supportedUsageFlags & VK_IMAGE_USAGE_TRANSFER_DST_BIT)) return fail("swapchain TRANSFER_DST", VK_ERROR_UNKNOWN);
    uint32_t fn = 0;
    vkGetPhysicalDeviceSurfaceFormatsKHR(c->phys, c->surface, &fn, NULL);
    VkSurfaceFormatKHR *fmts = malloc(fn * sizeof *fmts);
    vkGetPhysicalDeviceSurfaceFormatsKHR(c->phys, c->surface, &fn, fmts);
    VkSurfaceFormatKHR chosen = fmts[0];
    for (uint32_t i = 0; i < fn; i++) {
        if (fmts[i].format == VK_FORMAT_B8G8R8A8_UNORM || fmts[i].format == VK_FORMAT_R8G8B8A8_UNORM) {
            chosen = fmts[i];
            break;
        }
    }
    free(fmts);
    c->swapExtent = caps.currentExtent;
    if (c->swapExtent.width == 0xFFFFFFFFu) c->swapExtent = (VkExtent2D){(uint32_t)c->width, (uint32_t)c->height};
    VkSwapchainCreateInfoKHR si = {VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};
    si.surface = c->surface;
    si.minImageCount = caps.minImageCount;
    si.imageFormat = chosen.format;
    si.imageColorSpace = chosen.colorSpace;
    si.imageExtent = c->swapExtent;
    si.imageArrayLayers = 1;
    si.imageUsage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    si.imageSharingMode = VK_SHARING_MODE_EXCLUSIVE;
    si.preTransform = caps.currentTransform;
    si.compositeAlpha = (caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR)
                            ? VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR
                            : VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
    si.presentMode = VK_PRESENT_MODE_FIFO_KHR;
    si.clipped = VK_TRUE;
    CHECK(vkCreateSwapchainKHR(c->device, &si, NULL, &c->swapchain));
    vkGetSwapchainImagesKHR(c->device, c->swapchain, &c->swapCount, NULL);
    c->swapImages = malloc(c->swapCount * sizeof *c->swapImages);
    vkGetSwapchainImagesKHR(c->device, c->swapchain, &c->swapCount, c->swapImages);
    VkSemaphoreCreateInfo semi = {VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    CHECK(vkCreateSemaphore(c->device, &semi, NULL, &c->acquireSem));
    CHECK(vkCreateSemaphore(c->device, &semi, NULL, &c->renderSem));
    return 1;
}

static int create_pipeline(Ctx *c, const char *shaderDir) {
    VkShaderModule vs = load_shader(c, shaderDir, "scene.vert.spv");
    VkShaderModule fs = load_shader(c, shaderDir, "scene.frag.spv");
    if (!vs || !fs) return 0;

    VkDescriptorSetLayoutBinding b = {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL};
    VkDescriptorSetLayoutCreateInfo dli = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    dli.bindingCount = 1;
    dli.pBindings = &b;
    CHECK(vkCreateDescriptorSetLayout(c->device, &dli, NULL, &c->setLayout));
    VkPushConstantRange pcr = {VK_SHADER_STAGE_VERTEX_BIT, 0, 128};
    VkPipelineLayoutCreateInfo pli = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    pli.setLayoutCount = 1;
    pli.pSetLayouts = &c->setLayout;
    pli.pushConstantRangeCount = 1;
    pli.pPushConstantRanges = &pcr;
    CHECK(vkCreatePipelineLayout(c->device, &pli, NULL, &c->pipeLayout));

    VkPipelineShaderStageCreateInfo stages[2] = {
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL},
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL},
    };
    VkVertexInputBindingDescription vb = {0, VERTEX_FLOATS * sizeof(float), VK_VERTEX_INPUT_RATE_VERTEX};
    VkVertexInputAttributeDescription va[4] = {
        {0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0},
        {1, 0, VK_FORMAT_R32G32B32_SFLOAT, 3 * sizeof(float)},
        {2, 0, VK_FORMAT_R32G32B32_SFLOAT, 6 * sizeof(float)},
        {3, 0, VK_FORMAT_R32_SFLOAT, 9 * sizeof(float)},
    };
    VkPipelineVertexInputStateCreateInfo vi = {VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    vi.vertexBindingDescriptionCount = 1;
    vi.pVertexBindingDescriptions = &vb;
    vi.vertexAttributeDescriptionCount = 4;
    vi.pVertexAttributeDescriptions = va;
    VkPipelineInputAssemblyStateCreateInfo ia = {VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};
    ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkViewport vp = {0, 0, (float)c->width, (float)c->height, 0, 1};
    VkRect2D sc = {{0, 0}, {(uint32_t)c->width, (uint32_t)c->height}};
    VkPipelineViewportStateCreateInfo vps = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};
    vps.viewportCount = 1;
    vps.pViewports = &vp;
    vps.scissorCount = 1;
    vps.pScissors = &sc;
    VkPipelineRasterizationStateCreateInfo rs = {VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
    rs.polygonMode = VK_POLYGON_MODE_FILL;
    rs.cullMode = VK_CULL_MODE_NONE;
    rs.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE;
    rs.lineWidth = 1.0f;
    VkPipelineMultisampleStateCreateInfo ms = {VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    VkPipelineDepthStencilStateCreateInfo ds = {VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO};
    ds.depthTestEnable = VK_TRUE;
    ds.depthWriteEnable = VK_TRUE;
    ds.depthCompareOp = VK_COMPARE_OP_LESS;
    VkPipelineColorBlendAttachmentState cba = {0};
    cba.colorWriteMask = 0xF;
    VkPipelineColorBlendStateCreateInfo cb = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
    cb.attachmentCount = 1;
    cb.pAttachments = &cba;
    VkGraphicsPipelineCreateInfo gi = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
    gi.stageCount = 2;
    gi.pStages = stages;
    gi.pVertexInputState = &vi;
    gi.pInputAssemblyState = &ia;
    gi.pViewportState = &vps;
    gi.pRasterizationState = &rs;
    gi.pMultisampleState = &ms;
    gi.pDepthStencilState = &ds;
    gi.pColorBlendState = &cb;
    gi.layout = c->pipeLayout;
    gi.renderPass = c->renderPass;
    CHECK(vkCreateGraphicsPipelines(c->device, VK_NULL_HANDLE, 1, &gi, NULL, &c->pipeline));
    vkDestroyShaderModule(c->device, vs, NULL);
    vkDestroyShaderModule(c->device, fs, NULL);
    return 1;
}

static int build(Ctx *c, const char *shaderDir) {
    int wantWindow = c->window != NULL;
    if (!create_instance(c, wantWindow)) {
        if (!wantWindow || !(c->window = NULL, create_instance(c, 0))) {
            fprintf(stderr, "vkshim: cannot create a Vulkan instance\n");
            return 0;
        }
    }
    if (c->window && !SDL_Vulkan_CreateSurface(c->window, c->instance, NULL, &c->surface)) {
        fprintf(stderr, "vkshim: no Vulkan surface for the window (%s); rendering offscreen only\n", SDL_GetError());
        c->surface = VK_NULL_HANDLE;
    }
    if (!pick_device(c)) {
        if (c->surface != VK_NULL_HANDLE) {
            vkDestroySurfaceKHR(c->instance, c->surface, NULL);
            c->surface = VK_NULL_HANDLE;
            if (!pick_device(c)) return 0;
        } else {
            return 0;
        }
    }
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(c->phys, &props);
    snprintf(c->deviceName, sizeof c->deviceName, "%s", props.deviceName);
    vkGetPhysicalDeviceMemoryProperties(c->phys, &c->memProps);

    float prio = 1.0f;
    VkDeviceQueueCreateInfo qi = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qi.queueFamilyIndex = c->queueFamily;
    qi.queueCount = 1;
    qi.pQueuePriorities = &prio;
    const char *devExts[1] = {VK_KHR_SWAPCHAIN_EXTENSION_NAME};
    VkDeviceCreateInfo di = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    di.queueCreateInfoCount = 1;
    di.pQueueCreateInfos = &qi;
    di.enabledExtensionCount = c->surface != VK_NULL_HANDLE ? 1 : 0;
    di.ppEnabledExtensionNames = devExts;
    CHECK(vkCreateDevice(c->phys, &di, NULL, &c->device));
    vkGetDeviceQueue(c->device, c->queueFamily, 0, &c->queue);

    if (!make_image(c, COLOR_FORMAT, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                    VK_IMAGE_ASPECT_COLOR_BIT, &c->colorImage, &c->colorMem, &c->colorView)) return 0;
    if (!make_image(c, DEPTH_FORMAT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_IMAGE_ASPECT_DEPTH_BIT,
                    &c->depthImage, &c->depthMem, &c->depthView)) return 0;

    VkAttachmentDescription att[2] = {0};
    att[0].format = COLOR_FORMAT;
    att[0].samples = VK_SAMPLE_COUNT_1_BIT;
    att[0].loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
    att[0].storeOp = VK_ATTACHMENT_STORE_OP_STORE;
    att[0].stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
    att[0].stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
    att[0].initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    att[0].finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    att[1].format = DEPTH_FORMAT;
    att[1].samples = VK_SAMPLE_COUNT_1_BIT;
    att[1].loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
    att[1].storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
    att[1].stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
    att[1].stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
    att[1].initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    att[1].finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
    VkAttachmentReference cref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkAttachmentReference dref = {1, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub = {0};
    sub.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
    sub.colorAttachmentCount = 1;
    sub.pColorAttachments = &cref;
    sub.pDepthStencilAttachment = &dref;
    VkSubpassDependency dep = {0};
    dep.srcSubpass = VK_SUBPASS_EXTERNAL;
    dep.dstSubpass = 0;
    dep.srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT;
    dep.dstStageMask = dep.srcStageMask;
    dep.dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT;
    VkRenderPassCreateInfo rpi = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};
    rpi.attachmentCount = 2;
    rpi.pAttachments = att;
    rpi.subpassCount = 1;
    rpi.pSubpasses = &sub;
    rpi.dependencyCount = 1;
    rpi.pDependencies = &dep;
    CHECK(vkCreateRenderPass(c->device, &rpi, NULL, &c->renderPass));
    VkImageView views[2] = {c->colorView, c->depthView};
    VkFramebufferCreateInfo fbi = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    fbi.renderPass = c->renderPass;
    fbi.attachmentCount = 2;
    fbi.pAttachments = views;
    fbi.width = (uint32_t)c->width;
    fbi.height = (uint32_t)c->height;
    fbi.layers = 1;
    CHECK(vkCreateFramebuffer(c->device, &fbi, NULL, &c->framebuffer));

    VkDeviceSize pixelBytes = (VkDeviceSize)c->width * c->height * 4;
    if (!make_buffer(c, pixelBytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                     VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                     &c->readback, &c->readbackMem)) return 0;
    CHECK(vkMapMemory(c->device, c->readbackMem, 0, pixelBytes, 0, (void **)&c->pixels));
    if (!make_buffer(c, 12 * sizeof(float), VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
                     VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                     &c->sceneBuf, &c->sceneMem)) return 0;
    CHECK(vkMapMemory(c->device, c->sceneMem, 0, 12 * sizeof(float), 0, (void **)&c->sceneMapped));
    memset(c->sceneMapped, 0, 12 * sizeof(float));

    if (!create_pipeline(c, shaderDir)) return 0;

    VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1};
    VkDescriptorPoolCreateInfo dpi = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
    dpi.maxSets = 1;
    dpi.poolSizeCount = 1;
    dpi.pPoolSizes = &ps;
    CHECK(vkCreateDescriptorPool(c->device, &dpi, NULL, &c->descPool));
    VkDescriptorSetAllocateInfo dai = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};
    dai.descriptorPool = c->descPool;
    dai.descriptorSetCount = 1;
    dai.pSetLayouts = &c->setLayout;
    CHECK(vkAllocateDescriptorSets(c->device, &dai, &c->descSet));
    VkDescriptorBufferInfo dbi = {c->sceneBuf, 0, 12 * sizeof(float)};
    VkWriteDescriptorSet wds = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};
    wds.dstSet = c->descSet;
    wds.descriptorCount = 1;
    wds.descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
    wds.pBufferInfo = &dbi;
    vkUpdateDescriptorSets(c->device, 1, &wds, 0, NULL);

    VkCommandPoolCreateInfo cpi = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    cpi.queueFamilyIndex = c->queueFamily;
    CHECK(vkCreateCommandPool(c->device, &cpi, NULL, &c->cmdPool));
    VkCommandBufferAllocateInfo cai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cai.commandPool = c->cmdPool;
    cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cai.commandBufferCount = 1;
    CHECK(vkAllocateCommandBuffers(c->device, &cai, &c->cmd));
    VkFenceCreateInfo fi = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    CHECK(vkCreateFence(c->device, &fi, NULL, &c->fence));

    if (c->surface != VK_NULL_HANDLE) {
        if (create_swapchain(c)) {
            c->swapActive = 1;
        } else {
            fprintf(stderr, "vkshim: swapchain unavailable; rendering offscreen only\n");
        }
    }
    return 1;
}

void *vks_create(void *window, int width, int height, const char *shaderDir) {
    Ctx *c = calloc(1, sizeof *c);
    c->width = width;
    c->height = height;
    c->window = (SDL_Window *)window;
    if (!build(c, shaderDir)) {
        free(c);
        return NULL;
    }
    return c;
}

const char *vks_device_name(void *ctx) { return ((Ctx *)ctx)->deviceName; }
int vks_swapchain_active(void *ctx) { return ((Ctx *)ctx)->swapActive; }

int vks_upload_mesh(void *ctx, const float *verts, int vertexCount) {
    Ctx *c = ctx;
    if (c->meshCount >= MAX_MESHES) return -1;
    Mesh *m = &c->meshes[c->meshCount];
    VkDeviceSize size = (VkDeviceSize)vertexCount * VERTEX_FLOATS * sizeof(float);
    if (!make_buffer(c, size, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
                     VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                     &m->buffer, &m->memory)) return -1;
    void *dst;
    if (vkMapMemory(c->device, m->memory, 0, size, 0, &dst) != VK_SUCCESS) return -1;
    memcpy(dst, verts, (size_t)size);
    vkUnmapMemory(c->device, m->memory);
    m->vertexCount = (uint32_t)vertexCount;
    return c->meshCount++;
}

// params: lightDir(4) lightColor(4) ambient(4)
void vks_set_scene(void *ctx, const float *params) {
    memcpy(((Ctx *)ctx)->sceneMapped, params, 12 * sizeof(float));
}

int vks_begin_frame(void *ctx, float r, float g, float b) {
    Ctx *c = ctx;
    if (c->swapActive) {
        VkResult res = vkAcquireNextImageKHR(c->device, c->swapchain, UINT64_MAX, c->acquireSem, VK_NULL_HANDLE, &c->swapIndex);
        if (res != VK_SUCCESS && res != VK_SUBOPTIMAL_KHR) return fail("vkAcquireNextImageKHR", res);
    }
    CHECK(vkResetCommandBuffer(c->cmd, 0));
    VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(c->cmd, &bi));
    VkClearValue clears[2];
    clears[0].color = (VkClearColorValue){{r, g, b, 1.0f}};
    clears[1].depthStencil = (VkClearDepthStencilValue){1.0f, 0};
    VkRenderPassBeginInfo rb = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
    rb.renderPass = c->renderPass;
    rb.framebuffer = c->framebuffer;
    rb.renderArea = (VkRect2D){{0, 0}, {(uint32_t)c->width, (uint32_t)c->height}};
    rb.clearValueCount = 2;
    rb.pClearValues = clears;
    vkCmdBeginRenderPass(c->cmd, &rb, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(c->cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, c->pipeline);
    vkCmdBindDescriptorSets(c->cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, c->pipeLayout, 0, 1, &c->descSet, 0, NULL);
    return 1;
}

// mvp and model are 16 column-major floats each.
void vks_draw(void *ctx, int mesh, const float *mvp, const float *model) {
    Ctx *c = ctx;
    if (mesh < 0 || mesh >= c->meshCount) return;
    float push[32];
    memcpy(push, mvp, 16 * sizeof(float));
    memcpy(push + 16, model, 16 * sizeof(float));
    vkCmdPushConstants(c->cmd, c->pipeLayout, VK_SHADER_STAGE_VERTEX_BIT, 0, sizeof push, push);
    VkDeviceSize off = 0;
    vkCmdBindVertexBuffers(c->cmd, 0, 1, &c->meshes[mesh].buffer, &off);
    vkCmdDraw(c->cmd, c->meshes[mesh].vertexCount, 1, 0, 0);
}

static void image_barrier(VkCommandBuffer cmd, VkImage img, VkImageLayout from, VkImageLayout to,
                          VkAccessFlags srcAccess, VkAccessFlags dstAccess,
                          VkPipelineStageFlags srcStage, VkPipelineStageFlags dstStage) {
    VkImageMemoryBarrier b = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
    b.srcAccessMask = srcAccess;
    b.dstAccessMask = dstAccess;
    b.oldLayout = from;
    b.newLayout = to;
    b.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    b.image = img;
    b.subresourceRange = (VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    vkCmdPipelineBarrier(cmd, srcStage, dstStage, 0, 0, NULL, 0, NULL, 1, &b);
}

int vks_end_frame(void *ctx) {
    Ctx *c = ctx;
    vkCmdEndRenderPass(c->cmd);

    VkBufferImageCopy region = {0};
    region.imageSubresource = (VkImageSubresourceLayers){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
    region.imageExtent = (VkExtent3D){(uint32_t)c->width, (uint32_t)c->height, 1};
    vkCmdCopyImageToBuffer(c->cmd, c->colorImage, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, c->readback, 1, &region);

    if (c->swapActive) {
        VkImage dst = c->swapImages[c->swapIndex];
        image_barrier(c->cmd, dst, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                      0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT);
        VkImageBlit blit = {0};
        blit.srcSubresource = (VkImageSubresourceLayers){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
        blit.srcOffsets[1] = (VkOffset3D){c->width, c->height, 1};
        blit.dstSubresource = (VkImageSubresourceLayers){VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
        blit.dstOffsets[1] = (VkOffset3D){(int32_t)c->swapExtent.width, (int32_t)c->swapExtent.height, 1};
        vkCmdBlitImage(c->cmd, c->colorImage, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, dst,
                       VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &blit, VK_FILTER_LINEAR);
        image_barrier(c->cmd, dst, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                      VK_ACCESS_TRANSFER_WRITE_BIT, 0, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
    }
    CHECK(vkEndCommandBuffer(c->cmd));

    VkPipelineStageFlags waitStage = VK_PIPELINE_STAGE_TRANSFER_BIT;
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO};
    si.commandBufferCount = 1;
    si.pCommandBuffers = &c->cmd;
    if (c->swapActive) {
        si.waitSemaphoreCount = 1;
        si.pWaitSemaphores = &c->acquireSem;
        si.pWaitDstStageMask = &waitStage;
        si.signalSemaphoreCount = 1;
        si.pSignalSemaphores = &c->renderSem;
    }
    CHECK(vkResetFences(c->device, 1, &c->fence));
    CHECK(vkQueueSubmit(c->queue, 1, &si, c->fence));
    CHECK(vkWaitForFences(c->device, 1, &c->fence, VK_TRUE, UINT64_MAX));

    if (c->swapActive) {
        VkPresentInfoKHR pi = {VK_STRUCTURE_TYPE_PRESENT_INFO_KHR};
        pi.waitSemaphoreCount = 1;
        pi.pWaitSemaphores = &c->renderSem;
        pi.swapchainCount = 1;
        pi.pSwapchains = &c->swapchain;
        pi.pImageIndices = &c->swapIndex;
        VkResult res = vkQueuePresentKHR(c->queue, &pi);
        if (res != VK_SUCCESS && res != VK_SUBOPTIMAL_KHR) return fail("vkQueuePresentKHR", res);
    }
    return 1;
}

// RGBA8, width*height*4 bytes, valid after vks_end_frame until the next one.
const uint8_t *vks_pixels(void *ctx) { return ((Ctx *)ctx)->pixels; }

static uint32_t crc_table[256];
static void crc_init(void) {
    for (uint32_t n = 0; n < 256; n++) {
        uint32_t v = n;
        for (int k = 0; k < 8; k++) v = (v & 1) ? 0xEDB88320u ^ (v >> 1) : v >> 1;
        crc_table[n] = v;
    }
}
static uint32_t crc_update(uint32_t crc, const uint8_t *buf, size_t n) {
    for (size_t i = 0; i < n; i++) crc = crc_table[(crc ^ buf[i]) & 0xFF] ^ (crc >> 8);
    return crc;
}
static void put32(uint8_t *p, uint32_t v) {
    p[0] = v >> 24; p[1] = v >> 16; p[2] = v >> 8; p[3] = v;
}
static void write_chunk(FILE *f, const char *type, const uint8_t *data, uint32_t len) {
    uint8_t hdr[8];
    put32(hdr, len);
    memcpy(hdr + 4, type, 4);
    fwrite(hdr, 1, 8, f);
    if (len) fwrite(data, 1, len, f);
    uint32_t crc = crc_update(0xFFFFFFFFu, (const uint8_t *)type, 4);
    if (len) crc = crc_update(crc, data, len);
    uint8_t tail[4];
    put32(tail, crc ^ 0xFFFFFFFFu);
    fwrite(tail, 1, 4, f);
}

// Writes the last frame as an uncompressed (stored-deflate) RGB PNG.
int vks_save_png(void *ctx, const char *path) {
    Ctx *c = ctx;
    crc_init();
    size_t rowBytes = 1 + (size_t)c->width * 3;
    size_t rawLen = rowBytes * (size_t)c->height;
    uint8_t *raw = malloc(rawLen);
    for (int y = 0; y < c->height; y++) {
        uint8_t *row = raw + rowBytes * (size_t)y;
        row[0] = 0;
        for (int x = 0; x < c->width; x++) {
            const uint8_t *px = c->pixels + ((size_t)y * c->width + x) * 4;
            row[1 + x * 3] = px[0];
            row[2 + x * 3] = px[1];
            row[3 + x * 3] = px[2];
        }
    }
    size_t blocks = (rawLen + 65534) / 65535;
    size_t zlen = 2 + rawLen + blocks * 5 + 4;
    uint8_t *z = malloc(zlen);
    size_t zp = 0;
    z[zp++] = 0x78;
    z[zp++] = 0x01;
    uint32_t a = 1, b = 0;
    for (size_t i = 0; i < rawLen; i++) {
        a = (a + raw[i]) % 65521;
        b = (b + a) % 65521;
    }
    for (size_t off = 0; off < rawLen; off += 65535) {
        size_t n = rawLen - off < 65535 ? rawLen - off : 65535;
        z[zp++] = (off + n >= rawLen) ? 1 : 0;
        z[zp++] = n & 0xFF;
        z[zp++] = n >> 8;
        z[zp++] = ~n & 0xFF;
        z[zp++] = (~n >> 8) & 0xFF;
        memcpy(z + zp, raw + off, n);
        zp += n;
    }
    put32(z + zp, (b << 16) | a);
    zp += 4;
    FILE *f = fopen(path, "wb");
    if (!f) {
        free(raw);
        free(z);
        return 0;
    }
    static const uint8_t sig[8] = {0x89, 'P', 'N', 'G', 0x0D, 0x0A, 0x1A, 0x0A};
    fwrite(sig, 1, 8, f);
    uint8_t ihdr[13];
    put32(ihdr, (uint32_t)c->width);
    put32(ihdr + 4, (uint32_t)c->height);
    ihdr[8] = 8; ihdr[9] = 2; ihdr[10] = 0; ihdr[11] = 0; ihdr[12] = 0;
    write_chunk(f, "IHDR", ihdr, 13);
    write_chunk(f, "IDAT", z, (uint32_t)zp);
    write_chunk(f, "IEND", NULL, 0);
    fclose(f);
    free(raw);
    free(z);
    return 1;
}

void vks_destroy(void *ctx) {
    Ctx *c = ctx;
    vkDeviceWaitIdle(c->device);
    for (int i = 0; i < c->meshCount; i++) {
        vkDestroyBuffer(c->device, c->meshes[i].buffer, NULL);
        vkFreeMemory(c->device, c->meshes[i].memory, NULL);
    }
    if (c->swapchain) {
        vkDestroySemaphore(c->device, c->acquireSem, NULL);
        vkDestroySemaphore(c->device, c->renderSem, NULL);
        vkDestroySwapchainKHR(c->device, c->swapchain, NULL);
        free(c->swapImages);
    }
    vkDestroyFence(c->device, c->fence, NULL);
    vkDestroyCommandPool(c->device, c->cmdPool, NULL);
    vkDestroyDescriptorPool(c->device, c->descPool, NULL);
    vkDestroyPipeline(c->device, c->pipeline, NULL);
    vkDestroyPipelineLayout(c->device, c->pipeLayout, NULL);
    vkDestroyDescriptorSetLayout(c->device, c->setLayout, NULL);
    vkDestroyBuffer(c->device, c->sceneBuf, NULL);
    vkFreeMemory(c->device, c->sceneMem, NULL);
    vkDestroyBuffer(c->device, c->readback, NULL);
    vkFreeMemory(c->device, c->readbackMem, NULL);
    vkDestroyFramebuffer(c->device, c->framebuffer, NULL);
    vkDestroyRenderPass(c->device, c->renderPass, NULL);
    vkDestroyImageView(c->device, c->colorView, NULL);
    vkDestroyImageView(c->device, c->depthView, NULL);
    vkDestroyImage(c->device, c->colorImage, NULL);
    vkDestroyImage(c->device, c->depthImage, NULL);
    vkFreeMemory(c->device, c->colorMem, NULL);
    vkFreeMemory(c->device, c->depthMem, NULL);
    vkDestroyDevice(c->device, NULL);
    if (c->surface) vkDestroySurfaceKHR(c->instance, c->surface, NULL);
    vkDestroyInstance(c->instance, NULL);
    free(c);
}
