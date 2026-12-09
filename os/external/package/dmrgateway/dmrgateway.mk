################################################################################
#
# dmrgateway
#
################################################################################

DMRGATEWAY_VERSION = $(call qstrip,$(BR2_PACKAGE_DMRGATEWAY_VERSION))
DMRGATEWAY_SITE = $(call github,g4klx,DMRGateway,$(DMRGATEWAY_VERSION))
DMRGATEWAY_LICENSE = GPL-2.0
DMRGATEWAY_LICENSE_FILES = LICENCE
DMRGATEWAY_DEPENDENCIES = mosquitto json-for-modern-cpp

# The upstream Makefile links with $(CFLAGS); pass target flags through it.
define DMRGATEWAY_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		CFLAGS="$(TARGET_CXXFLAGS) $(TARGET_LDFLAGS) -Wall -std=c++17 -MMD -MD -pthread" \
		DMRGateway
endef

define DMRGATEWAY_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/DMRGateway $(TARGET_DIR)/usr/bin/DMRGateway
endef

$(eval $(generic-package))
