################################################################################
#
# meshcore-display (prebuilt from this repository)
#
################################################################################

MESHCORE_DISPLAY_VERSION = local
MESHCORE_DISPLAY_SITE_METHOD = local
MESHCORE_DISPLAY_SITE = $(BR2_EXTERNAL_DMRBOOT_PATH)/package/meshcore-display
MESHCORE_DISPLAY_LICENSE = see repository
MESHCORE_DISPLAY_BINARY = $(call qstrip,$(BR2_PACKAGE_MESHCORE_DISPLAY_BINARY))

define MESHCORE_DISPLAY_INSTALL_TARGET_CMDS
	test -x "$(MESHCORE_DISPLAY_BINARY)" || { echo "meshcore-display: build it first (os/build.sh does)"; exit 1; }
	$(INSTALL) -D -m 0755 "$(MESHCORE_DISPLAY_BINARY)" $(TARGET_DIR)/usr/bin/meshcore-display
endef

$(eval $(generic-package))
