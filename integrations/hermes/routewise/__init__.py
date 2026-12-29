"""Routewise loopback provider. The visible model stays auto.

See ``live_events.ProgressScope`` for optional request-bound worker progress.
It is separate from SSE and this provider registration does not enable it.

Configuration (environment):
  ROUTEWISE_BASE_URL   Base URL of the Routewise server (default http://127.0.0.1:8766)
  ROUTEWISE_API_KEY    Routewise inference bearer
"""

from providers import register_provider
from providers.base import ProviderProfile

register_provider(ProviderProfile(
    name="routewise", display_name="Routewise (opt-in)",
    description="Local Routewise router; routes upstream while retaining auto in the UI",
    base_url="http://127.0.0.1:8766/v1", auth_type="api_key",
    env_vars=("ROUTEWISE_API_KEY",),
    supports_health_check=False, supports_model_listing=False,
    supports_vision=True,
    fallback_models=("auto",), model_capabilities={"auto": {"supports_tools": True, "supports_vision": True, "context_window": 100000}},
))
