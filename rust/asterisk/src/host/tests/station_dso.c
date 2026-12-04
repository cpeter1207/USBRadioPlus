/* Capability-only fixtures for the Asterisk station DSO lookup. */
#include "usbradioplus_product.h"
#include <stdint.h>

static UrpAstDescriptor product = {.abi_version = 1};
static const UrpAstDescriptor other = {.abi_version = 2};
static uint32_t variant;

static void destroy(void *owner)
{
	(void)owner;
}

const UrpAstDescriptor *urp_fixture_product(void)
{
	return &product;
}

const UrpAstDescriptor *urp_fixture_other_product(void)
{
	return &other;
}

#ifndef OMIT_PRODUCT
const UrpAstDescriptor *usbradioplus_product_descriptor_v1(void)
{
	return &product;
}
#endif

#ifndef OMIT_OWNERSHIP
static int copy(const UrpAstDescriptor *source, const void *prepared, void **out)
{
	(void)source;
	if (variant == 13) {
		*out = (void *)prepared;
		return 0;
	}
	return variant == 12 ? 0 : -9;
}

static int reserve(void *driver, const UrpBoundStationRequest *request,
		   const UrpAstChannelReserveArgs *args, void **out)
{
	(void)driver;
	(void)request;
	(void)args;
	(void)out;
	return -1;
}

static int stage(void *channel, const UrpBoundStationRequest *request)
{
	(void)channel;
	(void)request;
	return -1;
}

static int finish(void *channel, uint32_t commit)
{
	(void)channel;
	(void)commit;
	return -1;
}

static UrpStationOwnershipDescriptor ownership;

const UrpStationOwnershipDescriptor *usbradioplus_station_ownership_descriptor(void)
{
	ownership = (UrpStationOwnershipDescriptor){
		.struct_size = sizeof(ownership),
		.abi_version = 1,
		.capability_name = "usbradioplus.station-ownership1",
		.copy_prepared = copy,
		.channel_reserve = reserve,
		.channel_stage = stage,
		.channel_finish = finish,
	};
	switch (variant) {
	case 1:
		return NULL;
	case 2:
		return (const UrpStationOwnershipDescriptor *)(uintptr_t)1;
	case 3:
		ownership.struct_size = sizeof(uint32_t);
		break;
	case 4:
		ownership.abi_version = 2;
		break;
	case 5:
		ownership.capability_name = NULL;
		break;
	case 6:
		ownership.capability_name = "usbradioplus.unrelated1";
		break;
	case 7:
		ownership.copy_prepared = NULL;
		break;
	case 8:
		ownership.channel_reserve = NULL;
		break;
	case 9:
		ownership.channel_stage = NULL;
		break;
	case 10:
		ownership.channel_finish = NULL;
		break;
	}
	return &ownership;
}
#endif

void urp_fixture_variant(uint32_t selection)
{
	variant = selection;
	product.native_configuration_destroy = selection >= 11 ? destroy : NULL;
}
