################################################################################
#
# analog-system-endpoint (prebuilt by the image builder)
#
################################################################################

ANALOG_SYSTEM_ENDPOINT_VERSION = local
ANALOG_SYSTEM_ENDPOINT_SITE_METHOD = local
ANALOG_SYSTEM_ENDPOINT_SITE = $(BR2_EXTERNAL_DMRBOOT_PATH)/package/analog-system-endpoint
ANALOG_SYSTEM_ENDPOINT_LICENSE = GPL-3.0-only
ANALOG_SYSTEM_ENDPOINT_DEPENDENCIES = alsa-lib
ANALOG_SYSTEM_ENDPOINT_BINARY = $(call qstrip,$(BR2_PACKAGE_ANALOG_SYSTEM_ENDPOINT_BINARY))

define ANALOG_SYSTEM_ENDPOINT_INSTALL_TARGET_CMDS
	test -x "$(ANALOG_SYSTEM_ENDPOINT_BINARY)" || { echo "analog-system-endpoint: binary missing (the builder compiles it)"; exit 1; }
	$(INSTALL) -D -m 0755 "$(ANALOG_SYSTEM_ENDPOINT_BINARY)" $(TARGET_DIR)/usr/bin/analog-system-endpoint
endef

$(eval $(generic-package))
