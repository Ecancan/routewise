"""Resume only the instance belonging to the enabled Factory plugin."""


def handle(event_type, context):
    if event_type != 'gateway:startup':
        return
    from hermes_cli.plugins import get_plugin_command_handler

    handler = get_plugin_command_handler('factory')
    startup = getattr(handler, 'factory_startup', None)
    if startup is not None:
        startup()