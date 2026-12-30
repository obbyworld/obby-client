/* A C program that drives the whole typed surface.
 *
 * Rust tests exercise these functions as Rust. This one proves the generated header compiles as C
 * and that a C caller reaches every part of the engine without touching JSON. */

#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "obby_ffi.h"

/* One call hands over one buffer, so everything queued so far is read in a loop. */
static void expect_sent(obby_client_t *client, const char *needle) {
    char sent[8192] = {0};
    size_t used = 0;
    for (obby_bytes_t out = obby_client_poll_transmit(client); out.len > 0;
         out = obby_client_poll_transmit(client)) {
        assert(used + out.len < sizeof sent);
        memcpy(sent + used, out.ptr, out.len);
        used += out.len;
        obby_client_free_bytes(out);
    }
    assert(strstr(sent, needle) != NULL);
}

int main(void) {
    obby_config_t config = {.nick = "ctest", .retention = 50};
    obby_client_t *client = obby_client_new(&config);
    assert(client != NULL);

    const uint8_t seed[32] = {7};
    assert(obby_client_seed_random(client, seed, sizeof seed));
    assert(!obby_client_seed_random(client, seed, 31));
    obby_client_handle_connected(client, true);
    expect_sent(client, "CAP LS 302");

    const char *welcome = ":server CAP * LS :message-tags draft/chathistory draft/read-marker\r\n"
                          ":server CAP * ACK :message-tags draft/chathistory draft/read-marker\r\n"
                          ":server 001 ctest :Welcome\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)welcome, strlen(welcome));

    obby_event_t *event = obby_client_poll_event(client);
    assert(event != NULL);
    assert(obby_event_get_kind(event) == OBBY_EVENT_KIND_CAPABILITIES_ACKNOWLEDGED);
    obby_event_free(event);

    event = obby_client_poll_event(client);
    assert(event != NULL);
    assert(obby_event_get_kind(event) == OBBY_EVENT_KIND_REGISTERED);
    assert(strcmp(obby_event_text(event, OBBY_EVENT_FIELD_NICK), "ctest") == 0);
    assert(obby_event_text(event, OBBY_EVENT_FIELD_ACCOUNT) == NULL);
    assert(obby_event_json(event) != NULL);
    obby_event_free(event);

    assert(obby_client_join(client, "#obby", NULL));
    expect_sent(client, "JOIN #obby");

    assert(obby_client_send_message(client, "#obby", "hello from C"));
    expect_sent(client, "PRIVMSG #obby :hello from C");

    assert(obby_client_send(client, 7, "#obby", "agreed", "{\"reply_to\":\"msg123\"}"));
    expect_sent(client, "@+draft/reply=msg123 PRIVMSG #obby agreed");
    assert(!obby_client_send(client, 8, "#obby", "agreed", "not options"));

    assert(obby_client_set_typing(client, "#obby", "active"));
    expect_sent(client, "+typing=active");

    assert(obby_client_add_reaction(client, "#obby", "msg123", "\xf0\x9f\x91\x8d"));
    expect_sent(client, "TAGMSG #obby");

    assert(obby_client_fetch_history(client, "#obby", NULL, 50));
    expect_sent(client, "CHATHISTORY LATEST #obby * 50");

    const char *logged_in = ":server 900 ctest ctest!u@h ctest :Logged in\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)logged_in, strlen(logged_in));
    assert(obby_client_mark_read(client, "#obby", 1788688800123));
    expect_sent(client, "MARKREAD #obby timestamp=2026-09-06T10:00:00.123Z");

    const char *in_channel = ":server CAP ctest ACK :obsidianirc/voice\r\n"
                             ":ctest!u@h JOIN ^general\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)in_channel, strlen(in_channel));
    assert(obby_client_call_json(client) == NULL);
    assert(obby_client_send_voice_signal(client, "^general", "{\"type\":\"join\"}"));
    expect_sent(client, "TAGMSG ^general");
    assert(!obby_client_send_voice_signal(client, "^general", "not a frame"));

    const char *in_call =
        "@obsidianirc/rtc={\"type\":\"joined\"} :server TAGMSG ctest\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)in_call, strlen(in_call));
    char *call = obby_client_call_json(client);
    assert(call != NULL && strstr(call, "\"nick\":\"ctest\"") != NULL);
    obby_client_free_string(call);
    assert(obby_client_request_call_offer(client, "^general"));

    bool offer_needed = false;
    const char *kicked = ":op!u@h KICK ^general ctest :bye\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)kicked, strlen(kicked));
    bool ended = false;
    while ((event = obby_client_poll_event(client)) != NULL) {
        if (obby_event_get_kind(event) == OBBY_EVENT_KIND_CALL_OFFER_NEEDED) {
            offer_needed = true;
        }
        if (obby_event_get_kind(event) == OBBY_EVENT_KIND_CALL_ENDED) {
            ended = true;
            assert(strcmp(obby_event_text(event, OBBY_EVENT_FIELD_REASON), "kicked") == 0);
            assert(strcmp(obby_event_text(event, OBBY_EVENT_FIELD_CHANNEL), "^general") == 0);
        }
        obby_event_free(event);
    }
    assert(offer_needed && ended);

    assert(obby_client_answer_login(client, "{\"type\":\"code\",\"code\":\"123456\"}"));
    assert(!obby_client_answer_login(client, "123456"));

#define CAPS "draft/account-registration draft/account-recovery draft/account-2fa " \
             "draft/persistence soju.im/bouncer-networks draft/webpush"
    const char *offer = ":server CAP * LS :" CAPS "\r\n"
                        ":server CAP * ACK :" CAPS "\r\n"
                        ":server REGISTER VERIFICATION_REQUIRED alice :Check your mail\r\n";
    obby_client_handle_bytes(client, (const uint8_t *)offer, strlen(offer));
    event = obby_client_poll_event(client);
    while (event != NULL && obby_event_get_kind(event) != OBBY_EVENT_KIND_ACCOUNT) {
        obby_event_free(event);
        event = obby_client_poll_event(client);
    }
    assert(event != NULL);
    assert(strcmp(obby_event_text(event, OBBY_EVENT_FIELD_STEP), "verification_required") == 0);
    assert(strcmp(obby_event_text(event, OBBY_EVENT_FIELD_ACCOUNT), "alice") == 0);
    obby_event_free(event);

    assert(obby_client_register(client, "alice", NULL, "hunter2hunter2"));
    expect_sent(client, "REGISTER alice * hunter2hunter2");
    assert(!obby_client_register(client, "alice", NULL, NULL));
    assert(obby_client_verify(client, "alice", "123456"));
    expect_sent(client, "VERIFY alice 123456");
    assert(obby_client_request_recovery(client, "alice"));
    expect_sent(client, "RECOVER REQUEST alice");
    assert(obby_client_confirm_recovery(client, "alice", "123456"));
    expect_sent(client, "RECOVER CONFIRM alice 123456");
    assert(obby_client_set_password(client, "new password"));
    expect_sent(client, "SETPASS :new password");
    assert(obby_client_manage_two_factor(client, "{\"type\":\"list\"}"));
    expect_sent(client, "2FA LIST");
    assert(!obby_client_manage_two_factor(client, "list"));
    assert(obby_client_set_persistence(client, "server_default"));
    expect_sent(client, "PERSISTENCE SET DEFAULT");
    assert(!obby_client_set_persistence(client, "sometimes"));
    assert(obby_client_manage_bouncer(client, "{\"type\":\"list\"}"));
    expect_sent(client, "BOUNCER LISTNETWORKS");
    assert(obby_client_register_push(client, "https://push.example/a", "key", "shared"));
    expect_sent(client, "WEBPUSH REGISTER https://push.example/a p256dh=key;auth=shared");
    assert(obby_client_unregister_push(client, "https://push.example/a"));
    expect_sent(client, "WEBPUSH UNREGISTER https://push.example/a");

    const char *nicks[] ={"alice", "bob"};
    assert(obby_client_watch_nicks(client, nicks, 2));
    expect_sent(client, "MONITOR + alice,bob");

    obby_client_check_link(client, 1000, 1788688800123);
    expect_sent(client, "PING ctest");
    assert(obby_client_update_config(client, "{\"nick\":\"other\"}"));
    assert(!obby_client_update_config(client, "not a config"));
    obby_client_reconnect_now(client);

    assert(obby_client_quit(client, "bye"));
    expect_sent(client, "QUIT bye");

    uint64_t timeout = 0;
    obby_client_poll_timeout(client, &timeout);

    obby_client_free(client);
    printf("obby-client %s: the C surface works\n", obby_client_version());
    return 0;
}
