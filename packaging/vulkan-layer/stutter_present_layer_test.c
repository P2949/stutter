/* Drives the present layer with a stand-in loader chain and driver: no GPU, no Vulkan loader.
 * Run by xtask/tests/vulkan_layer.rs as `harness frames|stalled SOCKET`. */
#include "stutter_present_layer.c"

#define CHECK(condition) \
    do { if (!(condition)) { fprintf(stderr, "failed at line %d: %s\n", __LINE__, #condition); exit(1); } } while (0)

static char instance_object, device_object;
static unsigned long presents;

static VKAPI_ATTR VkResult VKAPI_CALL fake_create_instance(const VkInstanceCreateInfo *ci,
        const VkAllocationCallbacks *alloc, VkInstance *instance) {
    (void)ci; (void)alloc;
    *instance = (VkInstance)&instance_object;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL fake_create_device(VkPhysicalDevice pd, const VkDeviceCreateInfo *ci,
        const VkAllocationCallbacks *alloc, VkDevice *device) {
    (void)pd; (void)ci; (void)alloc;
    *device = (VkDevice)&device_object;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL fake_present(VkQueue queue, const VkPresentInfoKHR *info) {
    (void)queue; (void)info;
    presents++;
    return VK_SUCCESS;
}

/* As the loader specification has it: only global commands may be looked up without an instance. */
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL fake_gipa(VkInstance instance, const char *name) {
    if (!strcmp(name, "vkCreateInstance")) return (PFN_vkVoidFunction)fake_create_instance;
    if (!strcmp(name, "vkCreateDevice") && instance == (VkInstance)&instance_object)
        return (PFN_vkVoidFunction)fake_create_device;
    return NULL;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL fake_gdpa(VkDevice device, const char *name) {
    (void)device;
    return !strcmp(name, "vkQueuePresentKHR") ? (PFN_vkVoidFunction)fake_present : NULL;
}

static PFN_vkQueuePresentKHR layered_present(void) {
    VkNegotiateLayerInterface negotiated = {.loaderLayerInterfaceVersion = 2};
    CHECK(vkNegotiateLoaderLayerInterfaceVersion(&negotiated) == VK_SUCCESS);

    VkLayerInstanceLink instance_link = {.pfnNextGetInstanceProcAddr = fake_gipa};
    VkLayerInstanceCreateInfo instance_chain = {
        .sType = VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO, .function = VK_LAYER_LINK_INFO};
    instance_chain.u.pLayerInfo = &instance_link;
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pNext = &instance_chain};
    VkInstance instance;
    PFN_vkCreateInstance create_instance =
        (PFN_vkCreateInstance)negotiated.pfnGetInstanceProcAddr(NULL, "vkCreateInstance");
    CHECK(create_instance(&instance_info, NULL, &instance) == VK_SUCCESS);

    VkLayerDeviceLink device_link = {
        .pfnNextGetInstanceProcAddr = fake_gipa, .pfnNextGetDeviceProcAddr = fake_gdpa};
    VkLayerDeviceCreateInfo device_chain = {
        .sType = VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO, .function = VK_LAYER_LINK_INFO};
    device_chain.u.pLayerInfo = &device_link;
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &device_chain};
    VkDevice device;
    PFN_vkCreateDevice create_device =
        (PFN_vkCreateDevice)negotiated.pfnGetInstanceProcAddr(instance, "vkCreateDevice");
    CHECK(create_device((VkPhysicalDevice)NULL, &device_info, NULL, &device) == VK_SUCCESS);

    PFN_vkQueuePresentKHR present =
        (PFN_vkQueuePresentKHR)negotiated.pfnGetDeviceProcAddr(device, "vkQueuePresentKHR");
    CHECK(present != NULL);
    return present;
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    CHECK(strlen(argv[2]) < sizeof addr.sun_path);
    strcpy(addr.sun_path, argv[2]);
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&addr, sizeof addr) == 0);
    CHECK(listen(listener, 1) == 0);
    CHECK(setenv("STUTTER_FRAME_SOCKET", argv[2], 1) == 0);
    PFN_vkQueuePresentKHR present = layered_present();

    int full = !strcmp(argv[1], "backlog");
    if (full) {
        /* Connections nobody accepts, until the listener takes no more. */
        CHECK(listen(listener, 0) == 0);
        int refused = 0;
        for (int i = 0; i < 64 && !refused; i++) {
            int queued = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0);
            CHECK(queued >= 0);
            refused = connect(queued, (struct sockaddr *)&addr, sizeof addr) != 0;
        }
        CHECK(refused);
        CHECK(present((VkQueue)NULL, NULL) == VK_SUCCESS);
        CHECK(presents == 1 && failed == 1 && sock == -1);
        return 0;
    }
    int stalled = !strcmp(argv[1], "stalled");
    unsigned long wanted = stalled ? 200000 : 3;
    for (unsigned long i = 0; i < wanted; i++) CHECK(present((VkQueue)NULL, NULL) == VK_SUCCESS);
    CHECK(presents == wanted);

    int peer = accept(listener, NULL, NULL);
    CHECK(peer >= 0);
    if (stalled) {
        /* A consumer that never reads: every present returned and the layer gave up on the socket. */
        CHECK(failed == 1 && sock == -1);
        return 0;
    }
    CHECK(failed == 0 && sock >= 0);
    close(sock);
    char received[1024];
    size_t used = 0;
    ssize_t n;
    while ((n = read(peer, received + used, sizeof received - 1 - used)) > 0) used += (size_t)n;
    received[used] = '\0';
    fputs(received, stdout);
    return 0;
}
