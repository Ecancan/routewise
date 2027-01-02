"""Opt-in, single-profile Hermes Telegram gateway integration for Routewise Factory."""

import logging
import sqlite3

from .client import FactoryError, NUMBER
from .outbox import Factory

LOG = logging.getLogger(__name__)


class TelegramRoute:
    def __init__(self, runner, platform, source_type):
        self.runner = runner
        self.platform = platform
        self.source_type = source_type
        self.config = None

    def bot(self):
        adapter = self.runner._primary_adapters().get(self.platform)
        if adapter is None or not adapter.is_connected:
            return None
        bot = getattr(adapter, '_bot', None)
        try:
            return bot if str(bot.id) == self.config.bot else None
        except (AttributeError, RuntimeError):
            return None

    def admits(self, source):
        user = self.config.user
        if not (source is not None and source.platform == self.platform and source.chat_type == 'dm'
                and str(source.chat_id) == str(source.user_id) == user and not source.thread_id
                and not source.is_bot and not getattr(source, 'delivered_via_upstream_relay', False)):
            return False
        owner = self.runner._transport_owner(source)
        return (owner is not None and owner[0] is self.runner._primary_adapters().get(self.platform)
                and self.bot() is not None and self.runner._is_user_authorized_for_source(source))

    def sender(self):
        bot = self.bot()
        user = self.config.user
        source = self.source_type(platform=self.platform, chat_id=user, chat_type='dm', user_id=user)
        if bot is None or not self.runner._is_user_authorized_for_source(source, allow_adapter_delegation=False):
            return None

        async def send(text):
            # One exact route, on the existing bot. No default channel, topic fallback or retries.
            result = await bot.send_message(chat_id=int(user), text=text, parse_mode=None,
                                            disable_web_page_preview=True)
            if (str(result.chat.id) != user or result.chat.type != 'private' or
                    getattr(result, 'is_topic_message', False) or
                    str(getattr(result.from_user, 'id', None)) != self.config.bot):
                raise FactoryError()
            return str(result.message_id)

        return send


class Gateway:
    def __init__(self):
        self.service = None
        self.route = None
        self.watcher = None

    def startup(self):
        from gateway.config import Platform
        from gateway.run import _gateway_runner_ref
        from gateway.session import SessionSource
        from hermes_constants import get_hermes_home

        runner = _gateway_runner_ref()
        home = get_hermes_home()
        if (runner is None or runner.config.multiplex_profiles or
                (self.watcher is not None and not self.watcher.done())):
            return
        route = TelegramRoute(runner, Platform.TELEGRAM, SessionSource)
        if not (home / 'routewise-factory' / 'settings.json').is_file():
            return
        self.watcher = runner._spawn_supervised(lambda: self.watch(home, route), 'routewise_factory_outbox', restart=False)

    async def watch(self, home, route):
        service = None
        try:
            try:
                service = Factory(home, route.sender)
            except (OSError, FactoryError, ValueError, sqlite3.Error, RecursionError):
                LOG.warning('Factory disabled: private settings or outbox unavailable.')
                return
            route.config = service.config
            self.service, self.route = service, route
            await service.run()
        finally:
            # Serialize close with an already-running slash handler.
            self.service = self.route = None
            if service is not None:
                async with service.lock:
                    service.close()

    async def command(self, raw_args='', *, source=None):
        service, route = self.service, self.route
        if service is None or route is None:
            return 'Factory is disabled on this Hermes route.'
        mid = str(getattr(source, 'message_id', ''))
        if not NUMBER.fullmatch(mid) or not route.admits(source):
            return 'Factory is not available on this Hermes route.'
        try:
            return await service.command(raw_args, mid)
        except (OSError, FactoryError, ValueError, sqlite3.Error):
            LOG.warning('Factory command unavailable; check the private outbox.')
            return 'Factory command not confirmed; contact the operator before retrying.'


def register(ctx):
    gateway = Gateway()

    async def command(raw_args='', *, source=None):
        return await gateway.command(raw_args, source=source)

    # The separate lifecycle hook starts the registered instance, not another worker.
    command.factory_startup = gateway.startup
    ctx.register_command('factory', handler=command, description='Routewise Factory job (opt-in pilot)',
                         args_hint='[projects|start|status|cancel|request]')
