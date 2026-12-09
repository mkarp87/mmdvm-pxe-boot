################################################################################
#
# p25gateway
#
################################################################################

P25GATEWAY_VERSION = $(call qstrip,$(BR2_PACKAGE_P25GATEWAY_VERSION))
P25GATEWAY_SITE = $(call github,g4klx,P25Clients,$(P25GATEWAY_VERSION))
P25GATEWAY_LICENSE = GPL-2.0
P25GATEWAY_LICENSE_FILES = LICENCE
P25GATEWAY_DEPENDENCIES = mosquitto json-for-modern-cpp

define P25GATEWAY_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D)/P25Gateway \
		CC="$(TARGET_CC)" CXX="$(TARGET_CXX)" \
		CFLAGS="$(TARGET_CXXFLAGS) $(TARGET_LDFLAGS) -Wall -std=c++17 -MMD -MD -pthread" \
		P25Gateway
endef

define P25GATEWAY_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/P25Gateway/P25Gateway $(TARGET_DIR)/usr/bin/P25Gateway
endef

$(eval $(generic-package))
